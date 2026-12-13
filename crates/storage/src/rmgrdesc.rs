//! WAL record names (src/backend/access/rmgrdesc/*desc.c `*_identify`) and
//! descriptions (`*_desc`), as pg_walinspect and pg_waldump print them.

use crate::xlog::RMGR_NAMES;
use crate::xlogreader::Rec;

/// `GetRmgr(rmid).rm_name`; `None` for a custom resource manager.
pub fn rm_name(rmid: u8) -> Option<&'static str> {
    RMGR_NAMES.get(rmid as usize).copied()
}

const XLOG: &[(u8, &str)] = &[
    (0x00, "CHECKPOINT_SHUTDOWN"),
    (0x10, "CHECKPOINT_ONLINE"),
    (0x20, "NOOP"),
    (0x30, "NEXTOID"),
    (0x40, "SWITCH"),
    (0x50, "BACKUP_END"),
    (0x60, "PARAMETER_CHANGE"),
    (0x70, "RESTORE_POINT"),
    (0x80, "FPW_CHANGE"),
    (0x90, "END_OF_RECOVERY"),
    (0xA0, "FPI_FOR_HINT"),
    (0xB0, "FPI"),
    (0xC0, "ASSIGN_LSN"),
    (0xD0, "OVERWRITE_CONTRECORD"),
    (0xE0, "CHECKPOINT_REDO"),
    (0xF0, "LOGICAL_DECODING_STATUS_CHANGE"),
];
const XACT: &[(u8, &str)] = &[
    (0x00, "COMMIT"),
    (0x10, "PREPARE"),
    (0x20, "ABORT"),
    (0x30, "COMMIT_PREPARED"),
    (0x40, "ABORT_PREPARED"),
    (0x50, "ASSIGNMENT"),
    (0x60, "INVALIDATION"),
];
const SMGR: &[(u8, &str)] = &[(0x10, "CREATE"), (0x20, "TRUNCATE")];
const CLOG: &[(u8, &str)] = &[(0x00, "ZEROPAGE"), (0x10, "TRUNCATE")];
const DBASE: &[(u8, &str)] = &[
    (0x00, "CREATE_FILE_COPY"),
    (0x10, "CREATE_WAL_LOG"),
    (0x20, "DROP"),
];
const TBLSPC: &[(u8, &str)] = &[(0x00, "CREATE"), (0x10, "DROP")];
const MULTIXACT: &[(u8, &str)] = &[
    (0x00, "ZERO_OFF_PAGE"),
    (0x10, "ZERO_MEM_PAGE"),
    (0x20, "CREATE_ID"),
    (0x30, "TRUNCATE_ID"),
];
const RELMAP: &[(u8, &str)] = &[(0x00, "UPDATE")];
const STANDBY: &[(u8, &str)] = &[
    (0x00, "LOCK"),
    (0x10, "RUNNING_XACTS"),
    (0x20, "INVALIDATIONS"),
];
const HEAP2: &[(u8, &str)] = &[
    (0x00, "REWRITE"),
    (0x10, "PRUNE_ON_ACCESS"),
    (0x20, "PRUNE_VACUUM_SCAN"),
    (0x30, "PRUNE_VACUUM_CLEANUP"),
    (0x50, "MULTI_INSERT"),
    (0xD0, "MULTI_INSERT+INIT"),
    (0x60, "LOCK_UPDATED"),
    (0x70, "NEW_CID"),
];
const HEAP: &[(u8, &str)] = &[
    (0x00, "INSERT"),
    (0x80, "INSERT+INIT"),
    (0x10, "DELETE"),
    (0x20, "UPDATE"),
    (0xA0, "UPDATE+INIT"),
    (0x40, "HOT_UPDATE"),
    (0xC0, "HOT_UPDATE+INIT"),
    (0x30, "TRUNCATE"),
    (0x50, "HEAP_CONFIRM"),
    (0x60, "LOCK"),
    (0x70, "INPLACE"),
];
const BTREE: &[(u8, &str)] = &[
    (0x00, "INSERT_LEAF"),
    (0x10, "INSERT_UPPER"),
    (0x20, "INSERT_META"),
    (0x30, "SPLIT_L"),
    (0x40, "SPLIT_R"),
    (0x50, "INSERT_POST"),
    (0x60, "DEDUP"),
    (0xC0, "VACUUM"),
    (0x70, "DELETE"),
    (0xB0, "MARK_PAGE_HALFDEAD"),
    (0x80, "UNLINK_PAGE"),
    (0x90, "UNLINK_PAGE_META"),
    (0xA0, "NEWROOT"),
    (0xD0, "REUSE_PAGE"),
    (0xE0, "META_CLEANUP"),
];
const HASH: &[(u8, &str)] = &[
    (0x00, "INIT_META_PAGE"),
    (0x10, "INIT_BITMAP_PAGE"),
    (0x20, "INSERT"),
    (0x30, "ADD_OVFL_PAGE"),
    (0x40, "SPLIT_ALLOCATE_PAGE"),
    (0x50, "SPLIT_PAGE"),
    (0x60, "SPLIT_COMPLETE"),
    (0x70, "MOVE_PAGE_CONTENTS"),
    (0x80, "SQUEEZE_PAGE"),
    (0x90, "DELETE"),
    (0xA0, "SPLIT_CLEANUP"),
    (0xB0, "UPDATE_META_PAGE"),
    (0xC0, "VACUUM_ONE_PAGE"),
];
const GIN: &[(u8, &str)] = &[
    (0x10, "CREATE_PTREE"),
    (0x20, "INSERT"),
    (0x30, "SPLIT"),
    (0x40, "VACUUM_PAGE"),
    (0x90, "VACUUM_DATA_LEAF_PAGE"),
    (0x50, "DELETE_PAGE"),
    (0x60, "UPDATE_META_PAGE"),
    (0x70, "INSERT_LISTPAGE"),
    (0x80, "DELETE_LISTPAGE"),
];
const GIST: &[(u8, &str)] = &[
    (0x00, "PAGE_UPDATE"),
    (0x10, "DELETE"),
    (0x20, "PAGE_REUSE"),
    (0x30, "PAGE_SPLIT"),
    (0x60, "PAGE_DELETE"),
];
const SEQ: &[(u8, &str)] = &[(0x00, "LOG")];
const SPGIST: &[(u8, &str)] = &[
    (0x10, "ADD_LEAF"),
    (0x20, "MOVE_LEAFS"),
    (0x30, "ADD_NODE"),
    (0x40, "SPLIT_TUPLE"),
    (0x50, "PICKSPLIT"),
    (0x60, "VACUUM_LEAF"),
    (0x70, "VACUUM_ROOT"),
    (0x80, "VACUUM_REDIRECT"),
];
const BRIN: &[(u8, &str)] = &[
    (0x00, "CREATE_INDEX"),
    (0x10, "INSERT"),
    (0x90, "INSERT+INIT"),
    (0x20, "UPDATE"),
    (0xA0, "UPDATE+INIT"),
    (0x30, "SAMEPAGE_UPDATE"),
    (0x40, "REVMAP_EXTEND"),
    (0x50, "DESUMMARIZE"),
];
const COMMIT_TS: &[(u8, &str)] = &[(0x00, "ZEROPAGE"), (0x10, "TRUNCATE")];
const REPLORIGIN: &[(u8, &str)] = &[(0x00, "SET"), (0x10, "DROP")];
const LOGICALMSG: &[(u8, &str)] = &[(0x00, "MESSAGE")];

/// `rm_identify(info)` of resource manager `rmid` for `xl_info` `info`;
/// `None` when the record type is unknown.
// matches rmgrdesc/*desc.c *_identify
pub fn identify(rmid: u8, info: u8) -> Option<&'static str> {
    let (table, key) = match rmid {
        0 => (XLOG, info & 0xF0),
        1 => (XACT, info & 0x70),
        2 => (SMGR, info & 0xF0),
        3 => (CLOG, info & 0xF0),
        4 => (DBASE, info & 0xF0),
        5 => (TBLSPC, info & 0xF0),
        6 => (MULTIXACT, info & 0xF0),
        7 => (RELMAP, info & 0xF0),
        8 => (STANDBY, info & 0xF0),
        9 => (HEAP2, info & 0xF0),
        10 => (HEAP, info & 0xF0),
        11 => (BTREE, info & 0xF0),
        12 => (HASH, info & 0xF0),
        13 => (GIN, info & 0xF0),
        14 => (GIST, info & 0xF0),
        15 => (SEQ, info & 0xF0),
        16 => (SPGIST, info & 0xF0),
        17 => (BRIN, info & 0xF0),
        // (these two compare the whole xl_info)
        18 => (COMMIT_TS, info),
        19 => (REPLORIGIN, info),
        20 => return Some("Generic"),
        21 => (LOGICALMSG, info & 0xF0),
        _ => return None,
    };
    table.iter().find(|(k, _)| *k == key).map(|(_, n)| *n)
}

/// Little-endian reads that give `None` past the end (a short record
/// prints what it has).
struct Rd<'a>(&'a [u8]);

impl Rd<'_> {
    fn u8(&self, at: usize) -> Option<u8> {
        self.0.get(at).copied()
    }
    fn u16(&self, at: usize) -> Option<u16> {
        Some(u16::from_le_bytes(self.0.get(at..at + 2)?.try_into().ok()?))
    }
    fn u32(&self, at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(self.0.get(at..at + 4)?.try_into().ok()?))
    }
    fn i32(&self, at: usize) -> Option<i32> {
        self.u32(at).map(|v| v as i32)
    }
    fn u64(&self, at: usize) -> Option<u64> {
        Some(u64::from_le_bytes(self.0.get(at..at + 8)?.try_into().ok()?))
    }
    fn i64(&self, at: usize) -> Option<i64> {
        self.u64(at).map(|v| v as i64)
    }
    /// A `RelFileLocator` {spcOid, dbOid, relNumber}.
    fn locator(&self, at: usize) -> Option<crate::RelFileLocator> {
        Some(crate::RelFileLocator {
            spc: self.u32(at)?,
            db: self.u32(at + 4)?,
            rel: self.u32(at + 8)?,
            backend: None,
        })
    }
}

fn lsn(l: u64) -> String {
    format!("{:X}/{:08X}", l >> 32, l as u32)
}

/// `get_wal_level_string`.
fn wal_level(l: u32) -> &'static str {
    match l {
        0 => "minimal",
        1 => "replica",
        2 => "logical",
        _ => "?",
    }
}

/// rmgrdesc_utils.c `array_desc` of numbers.
fn array(v: impl IntoIterator<Item = String>) -> String {
    let v: Vec<String> = v.into_iter().collect();
    format!(" [{}]", v.join(", "))
}

/// heapdesc.c `infobits_desc`.
fn infobits(bits: u8, key: &str) -> String {
    let names = [
        (0x01, "IS_MULTI"),
        (0x02, "LOCK_ONLY"),
        (0x04, "EXCL_LOCK"),
        (0x08, "KEYSHR_LOCK"),
        (0x10, "KEYS_UPDATED"),
    ];
    let set: Vec<&str> = (names.iter())
        .filter(|(b, _)| bits & b != 0)
        .map(|(_, n)| *n)
        .collect();
    format!("{key}: [{}]", set.join(", "))
}

/// standbydesc.c `standby_desc_invalidations`: `nmsgs`
/// `SharedInvalidationMessage`s (16 bytes each) at `at`.
fn invalidations(d: &Rd, at: usize, nmsgs: i32, db: u32, ts: u32, initfile: bool) -> String {
    if nmsgs <= 0 {
        return String::new();
    }
    let mut s = String::new();
    if initfile {
        s += &format!("; relcache init file inval dbid {db} tsid {ts}");
    }
    s += "; inval msgs:";
    for i in 0..nmsgs as usize {
        let m = at + 16 * i;
        let id = d.u8(m).unwrap_or(0) as i8;
        let word = |o| d.u32(m + o).unwrap_or(0);
        s += &match id {
            0.. => format!(" catcache {id}"),
            -1 => format!(" catalog {}", word(8)),
            -2 => format!(" relcache {}", word(8)),
            -3 => " smgr".into(),
            -4 => format!(" relmap db {}", word(4)),
            -5 => format!(" snapshot {}", word(8)),
            -6 => format!(" relsync {}", word(8)),
            _ => format!(" unrecognized id {id}"),
        };
    }
    s
}

/// `rm_desc`: the record's description (empty: none). `ts` formats a
/// `TimestampTz` as `timestamptz_to_str` does (ISO, session time zone).
// matches src/backend/access/rmgrdesc/{xlog,xact,smgr,standby,heap,nbt}desc.c
// ponytail: the other resource managers (hash, gin, gist, spgist, brin,
// sequence, ...) print nothing; add their *_desc as needed.
pub fn desc(r: &Rec, ts: &dyn Fn(i64) -> String) -> String {
    describe(r, ts).unwrap_or_default()
}

fn describe(r: &Rec, ts: &dyn Fn(i64) -> String) -> Option<String> {
    let d = Rd(&r.main);
    let op = r.info & 0xF0;
    Some(match r.rmid {
        0 => xlog_desc(&d, op, ts)?,
        1 => xact_desc(r, &d, ts)?,
        2 => match op {
            // xl_smgr_create {rlocator, forkNum}
            0x10 => {
                let fork = match d.i32(12)? {
                    1 => crate::Fork::Fsm,
                    2 => crate::Fork::Vm,
                    3 => crate::Fork::Init,
                    _ => crate::Fork::Main,
                };
                d.locator(0)?.path(fork)
            }
            // xl_smgr_truncate {blkno, rlocator, flags}
            0x20 => format!(
                "{} to {} blocks flags {}",
                d.locator(4)?.path(crate::Fork::Main),
                d.u32(0)?,
                d.i32(16)?
            ),
            _ => String::new(),
        },
        // tblspc_desc: xl_tblspc_create_rec {ts_id, ts_path}, xl_tblspc_drop_rec {ts_id}
        5 => match op {
            0x00 => {
                let path = r.main.get(4..)?.split(|&b| b == 0).next()?;
                format!("{} \"{}\"", d.u32(0)?, String::from_utf8_lossy(path))
            }
            _ => d.u32(0)?.to_string(),
        },
        8 => match op {
            // xl_standby_locks {nlocks, {xid, dbOid, relOid}[]}
            0x00 => (0..d.i32(0)?.max(0) as usize)
                .map(|i| {
                    let at = 4 + 12 * i;
                    Some(format!(
                        "xid {} db {} rel {} ",
                        d.u32(at)?,
                        d.u32(at + 4)?,
                        d.u32(at + 8)?
                    ))
                })
                .collect::<Option<String>>()?,
            // xl_running_xacts {xcnt, subxcnt, subxid_overflow, nextXid,
            // oldestRunningXid, latestCompletedXid, xids[]}
            0x10 => {
                let (xcnt, subxcnt) = (d.i32(0)?.max(0) as usize, d.i32(4)?.max(0) as usize);
                let mut s = format!(
                    "nextXid {} latestCompletedXid {} oldestRunningXid {}",
                    d.u32(12)?,
                    d.u32(20)?,
                    d.u32(16)?
                );
                let xids = |from: usize, n: usize| -> Option<String> {
                    (from..from + n)
                        .map(|i| d.u32(24 + 4 * i).map(|x| format!(" {x}")))
                        .collect()
                };
                if xcnt > 0 {
                    s += &format!("; {xcnt} xacts:{}", xids(0, xcnt)?);
                }
                if d.u8(8)? != 0 {
                    s += "; subxid overflowed";
                }
                if subxcnt > 0 {
                    s += &format!("; {subxcnt} subxacts:{}", xids(xcnt, subxcnt)?);
                }
                s
            }
            // xl_invalidations {dbId, tsId, relcacheInitFileInval, nmsgs, msgs[]}
            0x20 => invalidations(&d, 16, d.i32(12)?, d.u32(0)?, d.u32(4)?, d.u8(8)? != 0),
            _ => String::new(),
        },
        9 => heap2_desc(r, &d, op & 0x70)?,
        10 => heap_desc(&d, op & 0x70)?,
        11 => btree_desc(r, &d, op)?,
        _ => String::new(),
    })
}

fn xlog_desc(d: &Rd, op: u8, ts: &dyn Fn(i64) -> String) -> Option<String> {
    let onoff = |b: u8| if b != 0 { "on" } else { "off" };
    let tf = |b: u8| if b != 0 { "true" } else { "false" };
    Some(match op {
        // CheckPoint
        0x00 | 0x10 => format!(
            "redo {}; tli {}; prev tli {}; fpw {}; wal_level {}; logical decoding {}; \
             xid {}:{}; oid {}; multi {}; offset {}; oldest xid {} in DB {}; \
             oldest multi {} in DB {}; oldest/newest commit timestamp xid: {}/{}; \
             oldest running xid {}; {}",
            lsn(d.u64(0)?),
            d.u32(8)?,
            d.u32(12)?,
            tf(d.u8(16)?),
            wal_level(d.u32(20)?),
            tf(d.u8(24)?),
            d.u32(36)?,
            d.u32(32)?,
            d.u32(40)?,
            d.u32(44)?,
            d.u64(48)?,
            d.u32(56)?,
            d.u32(60)?,
            d.u32(64)?,
            d.u32(68)?,
            d.u32(80)?,
            d.u32(84)?,
            d.u32(88)?,
            if op == 0 { "shutdown" } else { "online" }
        ),
        0x30 => d.u32(0)?.to_string(),
        // xl_restore_point {rp_time, rp_name[64]}
        0x70 => {
            let name = d.0.get(8..)?;
            let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
            String::from_utf8_lossy(&name[..end]).into_owned()
        }
        0x50 => lsn(d.u64(0)?),
        // xl_parameter_change
        0x60 => format!(
            "max_connections={} max_worker_processes={} max_wal_senders={} \
             max_prepared_xacts={} max_locks_per_xact={} wal_level={} \
             wal_log_hints={} track_commit_timestamp={}",
            d.i32(0)?,
            d.i32(4)?,
            d.i32(8)?,
            d.i32(12)?,
            d.i32(16)?,
            wal_level(d.u32(20)?),
            onoff(d.u8(24)?),
            onoff(d.u8(25)?)
        ),
        0x80 | 0xF0 => tf(d.u8(0)?).into(),
        // xl_end_of_recovery {end_time, ThisTimeLineID, PrevTimeLineID, wal_level}
        0x90 => format!(
            "tli {}; prev tli {}; time {}; wal_level {}",
            d.u32(8)?,
            d.u32(12)?,
            ts(d.i64(0)?),
            wal_level(d.u32(16)?)
        ),
        // xl_overwrite_contrecord {overwritten_lsn, overwrite_time}
        0xD0 => format!("lsn {}; time {}", lsn(d.u64(0)?), ts(d.i64(8)?)),
        0xE0 => format!("wal_level {}", wal_level(d.u32(0)?)),
        _ => String::new(),
    })
}

fn xact_desc(r: &Rec, d: &Rd, ts: &dyn Fn(i64) -> String) -> Option<String> {
    let op = r.info & 0x70;
    // xl_xact_assignment {xtop, nsubxacts, xsub[]}
    if op == 0x50 {
        let subs: Option<String> = (0..d.i32(4)?.max(0) as usize)
            .map(|i| d.u32(8 + 4 * i).map(|x| format!(" {x}")))
            .collect();
        return Some(format!("xtop {}: subxacts:{}", d.u32(0)?, subs?));
    }
    // commit (0x00, 0x30) and abort (0x20, 0x40): ParseCommitRecord
    if !matches!(op, 0x00 | 0x20 | 0x30 | 0x40) {
        return Some(String::new());
    }
    let commit = matches!(op, 0x00 | 0x30);
    let mut at = 8;
    let xinfo = if r.info & 0x80 != 0 {
        at += 4;
        d.u32(8)?
    } else {
        0
    };
    let (mut db, mut tsid) = (0, 0);
    if xinfo & 1 != 0 {
        (db, tsid) = (d.u32(at)?, d.u32(at + 4)?);
        at += 8;
    }
    let mut subxacts = String::new();
    if xinfo & 2 != 0 {
        let n = d.i32(at)?.max(0) as usize;
        if n > 0 {
            subxacts = "; subxacts:".into();
            for i in 0..n {
                subxacts += &format!(" {}", d.u32(at + 4 + 4 * i)?);
            }
        }
        at += 4 + 4 * n;
    }
    let mut rels = String::new();
    if xinfo & 4 != 0 {
        let n = d.i32(at)?.max(0) as usize;
        if n > 0 {
            rels = "; rels:".into();
            for i in 0..n {
                rels += &format!(" {}", d.locator(at + 4 + 12 * i)?.path(crate::Fork::Main));
            }
        }
        at += 4 + 12 * n;
    }
    let mut stats = String::new();
    if xinfo & 0x100 != 0 {
        // xl_xact_stats_item {kind, dboid, objid_lo, objid_hi}
        let n = d.i32(at)?.max(0) as usize;
        if n > 0 {
            stats = "; dropped stats:".into();
            for i in 0..n {
                let s = at + 4 + 16 * i;
                let objid = (d.u32(s + 12)? as u64) << 32 | d.u32(s + 8)? as u64;
                stats += &format!(" {}/{}/{objid}", d.i32(s)?, d.u32(s + 4)?);
            }
        }
        at += 4 + 16 * n;
    }
    let mut invals = String::new();
    if xinfo & 8 != 0 {
        let n = d.i32(at)?;
        invals = invalidations(d, at + 4, n, db, tsid, xinfo & (1 << 30) != 0);
        at += 4 + 16 * n.max(0) as usize;
    }
    let mut twophase = 0;
    if xinfo & 0x10 != 0 {
        twophase = d.u32(at)?;
        at += 4;
        if xinfo & 0x80 != 0 {
            let rest = d.0.get(at..)?;
            at += rest.iter().position(|&b| b == 0).unwrap_or(rest.len()) + 1;
        }
    }
    let origin = if xinfo & 0x20 != 0 {
        format!(
            "; origin: node {}, lsn {}, at {}",
            r.origin,
            lsn(d.u64(at)?),
            ts(d.i64(at + 8)?)
        )
    } else {
        String::new()
    };
    let mut s = String::new();
    if twophase != 0 {
        s += &format!("{twophase}: ");
    }
    s += &ts(d.i64(0)?);
    s += &rels;
    s += &subxacts;
    if commit {
        s += &stats;
        s += &invals;
        if xinfo & (1 << 29) != 0 {
            s += "; apply_feedback";
        }
        if xinfo & (1 << 31) != 0 {
            s += "; sync";
        }
        s += &origin;
    } else {
        s += &origin;
        s += &stats;
    }
    Some(s)
}

fn heap_desc(d: &Rd, op: u8) -> Option<String> {
    // xl_heap_delete / xl_heap_lock {xmax, offnum, infobits_set, flags}
    let lockish = |d: &Rd| -> Option<String> {
        Some(format!(
            "xmax: {}, off: {}, {}, flags: 0x{:02X}",
            d.u32(0)?,
            d.u16(4)?,
            infobits(d.u8(6)?, "infobits"),
            d.u8(7)?
        ))
    };
    Some(match op {
        // xl_heap_insert {offnum, flags}
        0x00 => format!("off: {}, flags: 0x{:02X}", d.u16(0)?, d.u8(2)?),
        0x10 | 0x60 => lockish(d)?,
        // xl_heap_update {old_xmax, old_offnum, old_infobits_set, flags,
        // new_xmax, new_offnum}
        0x20 | 0x40 => format!(
            "old_xmax: {}, old_off: {}, {}, flags: 0x{:02X}, new_xmax: {}, new_off: {}",
            d.u32(0)?,
            d.u16(4)?,
            infobits(d.u8(6)?, "old_infobits"),
            d.u8(7)?,
            d.u32(8)?,
            d.u16(12)?
        ),
        // xl_heap_truncate {dbId, nrelids, flags, relids[]}
        0x30 => {
            let flags = d.u8(8)?;
            let names: Vec<&str> = [(1, "CASCADE"), (2, "RESTART_SEQS")]
                .iter()
                .filter(|(b, _)| flags & b != 0)
                .map(|(_, n)| *n)
                .collect();
            let n = d.u32(4)?;
            let relids: Option<Vec<String>> = (0..n as usize)
                .map(|i| d.u32(12 + 4 * i).map(|o| o.to_string()))
                .collect();
            format!(
                "flags: [{}], nrelids: {n}, relids:{}",
                names.join(", "),
                array(relids?)
            )
        }
        0x50 => format!("off: {}", d.u16(0)?),
        // xl_heap_inplace {offnum, dbId, tsId, relcacheInitFileInval, nmsgs, msgs[]}
        0x70 => format!(
            "off: {}{}",
            d.u16(0)?,
            invalidations(d, 20, d.i32(16)?, d.u32(4)?, d.u32(8)?, d.u8(12)? != 0)
        ),
        _ => String::new(),
    })
}

fn heap2_desc(r: &Rec, d: &Rd, op: u8) -> Option<String> {
    let blk0 = r.block(0).filter(|b| !b.data.is_empty());
    Some(match op {
        // xl_heap_prune {flags} [conflict xid]; block 0's data:
        // heap_xlog_deserialize_prune_and_freeze
        0x10..=0x30 => {
            let flags = d.u16(0)?;
            let mut s = String::new();
            if flags & (1 << 3) != 0 {
                s += &format!("snapshotConflictHorizon: {}", d.u32(2)?);
            }
            s += &format!(
                ", isCatalogRel: {}",
                if flags & (1 << 1) != 0 { 'T' } else { 'F' }
            );
            if flags & (1 << 8) != 0 {
                s += &format!(
                    ", vm_flags: 0x{:02X}",
                    1 | if flags & (1 << 9) != 0 { 2 } else { 0 }
                );
            }
            if let Some(b) = blk0 {
                let b = Rd(&b.data);
                let mut at = 0;
                let mut plans = Vec::new();
                if flags & (1 << 4) != 0 {
                    // xlhp_freeze_plans {nplans, plans[]}: xlhp_freeze_plan
                    // {xmax, t_infomask2, t_infomask, frzflags, ntuples}
                    let n = b.u16(0)? as usize;
                    at = 4;
                    for _ in 0..n {
                        plans.push((b.u32(at)?, b.u16(at + 4)?, b.u16(at + 6)?, b.u16(at + 10)?));
                        at += 12;
                    }
                }
                let mut items = |bit: u16, per: usize| -> Option<Vec<u16>> {
                    if flags & bit == 0 {
                        return Some(Vec::new());
                    }
                    let n = b.u16(at)? as usize * per;
                    let v = (0..n).map(|i| b.u16(at + 2 + 2 * i)).collect();
                    at += 2 + 2 * n;
                    v
                };
                let redirected = items(1 << 5, 2)?;
                let dead = items(1 << 6, 1)?;
                let unused = items(1 << 7, 1)?;
                s += &format!(
                    ", nplans: {}, nredirected: {}, ndead: {}, nunused: {}",
                    plans.len(),
                    redirected.len() / 2,
                    dead.len(),
                    unused.len()
                );
                if !plans.is_empty() {
                    let mut v = Vec::new();
                    for (xmax, im2, im, n) in plans {
                        let offs: Option<Vec<String>> = (0..n as usize)
                            .map(|i| b.u16(at + 2 * i).map(|o| o.to_string()))
                            .collect();
                        at += 2 * n as usize;
                        v.push(format!(
                            "{{ xmax: {xmax}, infomask: {im}, infomask2: {im2}, ntuples: {n}, offsets:{} }}",
                            array(offs?)
                        ));
                    }
                    s += &format!(", plans:{}", array(v));
                }
                if !redirected.is_empty() {
                    let v = redirected.chunks(2).map(|p| format!("{}->{}", p[0], p[1]));
                    s += &format!(", redirected:{}", array(v));
                }
                let nums = |v: &[u16]| array(v.iter().map(|o| o.to_string()));
                if !dead.is_empty() {
                    s += &format!(", dead:{}", nums(&dead));
                }
                if !unused.is_empty() {
                    s += &format!(", unused:{}", nums(&unused));
                }
            }
            s
        }
        // xl_heap_multi_insert {flags, ntuples, offsets[]}
        0x50 => {
            let (flags, n) = (d.u8(0)?, d.u16(2)?);
            let mut s = format!("ntuples: {n}, flags: 0x{flags:02X}");
            if flags & (1 << 5) != 0 {
                s += ", vm_flags: 0x03";
            }
            if blk0.is_some() && r.info & 0x80 == 0 {
                let offs: Option<Vec<String>> = (0..n as usize)
                    .map(|i| d.u16(4 + 2 * i).map(|o| o.to_string()))
                    .collect();
                s += &format!(", offsets:{}", array(offs?));
            }
            s
        }
        // xl_heap_lock_updated {xmax, offnum, infobits_set, flags}
        0x60 => format!(
            "xmax: {}, off: {}, {}, flags: 0x{:02X}",
            d.u32(0)?,
            d.u16(4)?,
            infobits(d.u8(6)?, "infobits"),
            d.u8(7)?
        ),
        // xl_heap_new_cid {top_xid, cmin, cmax, combocid, target_locator,
        // target_tid}
        0x70 => {
            let l = d.locator(16)?;
            format!(
                "rel: {}/{}/{}, tid: {}/{}, cmin: {}, cmax: {}, combo: {}",
                l.spc,
                l.db,
                l.rel,
                (d.u16(28)? as u32) << 16 | d.u16(30)? as u32,
                d.u16(32)?,
                d.u32(4)?,
                d.u32(8)?,
                d.u32(12)?
            )
        }
        _ => String::new(),
    })
}

fn btree_desc(r: &Rec, d: &Rd, op: u8) -> Option<String> {
    // nbtdesc.c delvacuum_desc: block 0's deleted offsets, updated
    // offsets, then xl_btree_update {ndeletedtids, ptids[]} each
    let delvacuum = |ndeleted: u16, nupdated: u16| -> Option<String> {
        let Some(b) = r.block(0).filter(|b| !b.data.is_empty()) else {
            return Some(String::new());
        };
        let b = Rd(&b.data);
        let deleted: Option<Vec<String>> = (0..ndeleted as usize)
            .map(|i| b.u16(2 * i).map(|o| o.to_string()))
            .collect();
        let mut s = format!(", deleted:{}, updated: [", array(deleted?));
        let offs = 2 * ndeleted as usize;
        let mut at = offs + 2 * nupdated as usize;
        for i in 0..nupdated as usize {
            let n = b.u16(at)? as usize;
            let ptids: Option<Vec<String>> = (0..n)
                .map(|p| b.u16(at + 2 + 2 * p).map(|t| t.to_string()))
                .collect();
            s += &format!(
                "{{ off: {}, nptids: {n}, ptids: [{}] }}",
                b.u16(offs + 2 * i)?,
                ptids?.join(", ")
            );
            if i + 1 < nupdated as usize {
                s += ", ";
            }
            at += 2 + 2 * n;
        }
        s.push(']');
        Some(s)
    };
    let tf = |b: u8| if b != 0 { 'T' } else { 'F' };
    // FullTransactionId as epoch:xid
    let fxid = |at: usize| -> Option<String> { Some(format!("{}:{}", d.u32(at + 4)?, d.u32(at)?)) };
    Some(match op {
        // xl_btree_insert {offnum}
        0x00 | 0x10 | 0x20 | 0x50 => format!("off: {}", d.u16(0)?),
        // xl_btree_split {level, firstrightoff, newitemoff, postingoff}
        0x30 | 0x40 => format!(
            "level: {}, firstrightoff: {}, newitemoff: {}, postingoff: {}",
            d.u32(0)?,
            d.u16(4)?,
            d.u16(6)?,
            d.u16(8)?
        ),
        // xl_btree_dedup {nintervals}
        0x60 => format!("nintervals: {}", d.u16(0)?),
        // xl_btree_vacuum {ndeleted, nupdated}
        0xC0 => {
            let (del, upd) = (d.u16(0)?, d.u16(2)?);
            format!("ndeleted: {del}, nupdated: {upd}{}", delvacuum(del, upd)?)
        }
        // xl_btree_delete {snapshotConflictHorizon, ndeleted, nupdated,
        // isCatalogRel}
        0x70 => {
            let (del, upd) = (d.u16(4)?, d.u16(6)?);
            format!(
                "snapshotConflictHorizon: {}, ndeleted: {del}, nupdated: {upd}, isCatalogRel: {}{}",
                d.u32(0)?,
                tf(d.u8(8)?),
                delvacuum(del, upd)?
            )
        }
        // xl_btree_mark_page_halfdead {poffset, leafblk, leftblk, rightblk,
        // topparent}
        0xB0 => format!(
            "topparent: {}, leaf: {}, left: {}, right: {}",
            d.u32(16)?,
            d.u32(4)?,
            d.u32(8)?,
            d.u32(12)?
        ),
        // xl_btree_unlink_page {leftsib, rightsib, level, safexid,
        // leafleftsib, leafrightsib, leaftopparent}
        0x80 | 0x90 => format!(
            "left: {}, right: {}, level: {}, safexid: {}, leafleft: {}, leafright: {}, leaftopparent: {}",
            d.u32(0)?,
            d.u32(4)?,
            d.u32(8)?,
            fxid(16)?,
            d.u32(24)?,
            d.u32(28)?,
            d.u32(32)?
        ),
        // xl_btree_newroot {rootblk, level}
        0xA0 => format!("level: {}", d.u32(4)?),
        // xl_btree_reuse_page {locator, block, snapshotConflictHorizon,
        // isCatalogRel}
        0xD0 => {
            let l = d.locator(0)?;
            format!(
                "rel: {}/{}/{}, snapshotConflictHorizon: {}, isCatalogRel: {}",
                l.spc,
                l.db,
                l.rel,
                fxid(16)?,
                tf(d.u8(24)?)
            )
        }
        // xl_btree_metadata in block 0 {version, root, level, fastroot,
        // fastlevel, last_cleanup_num_delpages}
        0xE0 => {
            let b = Rd(&r.block(0)?.data);
            format!("last_cleanup_num_delpages: {}", b.u32(20)?)
        }
        _ => String::new(),
    })
}
