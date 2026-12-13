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

/// `rm_desc`: the record's description (empty: none).
// ponytail: only the simplest records are described (heap INSERT, NEXTOID);
// the rest print nothing, as a record without a description does. Add the
// other *_desc functions as needed.
pub fn desc(r: &Rec) -> String {
    let u16_at = |o: usize| {
        r.main
            .get(o..o + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    match (r.rmid, r.info & 0x70) {
        // xl_heap_insert { offnum, flags }
        (10, 0x00) => match (u16_at(0), r.main.get(2)) {
            (Some(off), Some(flags)) => format!("off: {off}, flags: 0x{flags:02X}"),
            _ => String::new(),
        },
        // XLOG_NEXTOID: an Oid
        (0, 0x30) => match r.main.get(..4) {
            Some(b) => u32::from_le_bytes([b[0], b[1], b[2], b[3]]).to_string(),
            None => String::new(),
        },
        _ => String::new(),
    }
}
