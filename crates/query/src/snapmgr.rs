//! Exported snapshots: `pg_export_snapshot` writes a transaction's snapshot
//! to `pg_snapshots/<id>`, `SET TRANSACTION SNAPSHOT '<id>'` reads it back,
//! the file goes when the exporting transaction ends.
// matches src/backend/utils/time/snapmgr.c ExportSnapshot, ImportSnapshot,
// AtEOXact_Snapshot, DeleteAllExportedSnapshotFiles

use std::cell::RefCell;
use std::fmt::Write as _;

use errors::{Result, error, sqlstate};
use storage::xact::{Snapshot, xid_precedes};
use storage::{Smgr, Transaction, TransactionId};
use types::Oid;

/// `SNAPSHOT_EXPORT_DIR`.
pub const DIR: &str = "pg_snapshots";

/// What an exported snapshot file says.
#[derive(Debug, PartialEq)]
pub struct Exported {
    /// The exporter's virtual xid ([`Transaction::export_vxid`]).
    pub vxid: (u64, u64),
    pub pid: i32,
    pub db: Oid,
    /// `XactIsoLevel`: 0 read uncommitted .. 3 serializable.
    pub iso: i32,
    pub read_only: bool,
    pub snapshot: Snapshot,
}

/// `XactIsoLevel` of a `transaction_isolation` value.
pub fn iso_level(v: &str) -> i32 {
    match v {
        "read uncommitted" => 0,
        "repeatable read" => 2,
        "serializable" => 3,
        _ => 1,
    }
}

/// `ExportSnapshot`: write `snap` of `tx` (with our own xid and committed
/// subtransactions added as running), remember the file in `files` for
/// [`at_eoxact`] and return its name. `who`: (pid, database, iso, read only).
pub fn export(
    tx: &Transaction,
    snap: &Snapshot,
    who: (i32, Oid, i32, bool),
    files: &RefCell<Vec<String>>,
) -> Result<String> {
    if tx.nest_level() > 0 {
        return Err(error!(
            sqlstate::ACTIVE_SQL_TRANSACTION,
            "cannot export a snapshot from a subtransaction"
        ));
    }
    let vxid = tx.export_vxid(snap.xmin);
    let name = format!("{:08X}-{:08X}-{}", vxid.0, vxid.1, files.borrow().len() + 1);
    let mut xip = snap.xip.clone();
    if let Some(top) = tx.top_xid_if_any().filter(|&t| xid_precedes(t, snap.xmax)) {
        xip.push(top);
    }
    let mut subxip = snap.subxip.clone();
    subxip.extend(tx.committed_children());
    if snap.suboverflowed {
        subxip.clear();
    }
    let (pid, db, iso, ro) = who;
    let mut b = String::new();
    let _ = write!(
        b,
        "vxid:{}/{}\npid:{pid}\ndbid:{db}\niso:{iso}\nro:{}\nxmin:{}\nxmax:{}\nxcnt:{}\n",
        vxid.0,
        vxid.1,
        ro as i32,
        snap.xmin,
        snap.xmax,
        xip.len()
    );
    for x in &xip {
        let _ = writeln!(b, "xip:{x}");
    }
    let _ = write!(
        b,
        "sof:{}\nsxcnt:{}\n",
        snap.suboverflowed as u32,
        subxip.len()
    );
    for x in &subxip {
        let _ = writeln!(b, "sxp:{x}");
    }
    b.push_str("rec:0\n");
    let path = format!("{DIR}/{name}");
    // ponytail: replace_file fsyncs, which stock skips (the file need not
    // survive a crash)
    (tx.cluster().smgr).replace_file(&format!("{path}.tmp"), &path, b.as_bytes())?;
    files.borrow_mut().push(path);
    Ok(name)
}

/// `ImportSnapshot`'s identifier check and file parsing.
pub fn read(smgr: &Smgr, id: &str) -> Result<Exported> {
    if !id
        .bytes()
        .all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(&c) || c == b'-')
    {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid snapshot identifier: \"%s\"", id
        ));
    }
    let path = format!("{DIR}/{id}");
    let buf = smgr.read_file_all(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "snapshot \"%s\" does not exist", id
            )
        } else {
            let (code, m) = storage::smgr::file_error(&e);
            error!(
                code,
                "could not open file \"%s\" for reading: %m",
                path.clone(),
                m
            )
        }
    })?;
    parse(&String::from_utf8_lossy(&buf)).ok_or_else(|| {
        error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid snapshot data in file \"%s\"", path
        )
    })
}

fn parse(text: &str) -> Option<Exported> {
    let mut lines = text.split_inclusive('\n');
    let mut field = |prefix: &str| -> Option<String> {
        let l = lines.next()?.strip_prefix(prefix)?;
        Some(l.strip_suffix('\n')?.to_string())
    };
    let int = |s: String| s.trim().parse::<i64>().ok();
    let (owner, serial) = field("vxid:")?
        .split_once('/')
        .map(|(a, b)| (a.to_string(), b.to_string()))?;
    let vxid = (owner.parse::<u64>().ok()?, serial.parse::<u64>().ok()?);
    let pid = int(field("pid:")?)? as i32;
    let db = field("dbid:")?.parse::<Oid>().ok()?;
    let iso = int(field("iso:")?)? as i32;
    let read_only = int(field("ro:")?)? != 0;
    let xid = |s: String| s.parse::<TransactionId>().ok();
    let xmin = xid(field("xmin:")?)?;
    let xmax = xid(field("xmax:")?)?;
    let xcnt = int(field("xcnt:")?)?;
    // sanity-check the count (stock: GetMaxSnapshotXidCount)
    if !(0..1 << 24).contains(&xcnt) {
        return None;
    }
    let xip = (0..xcnt)
        .map(|_| xid(field("xip:")?))
        .collect::<Option<Vec<_>>>()?;
    let suboverflowed = int(field("sof:")?)? != 0;
    let sxcnt = int(field("sxcnt:")?)?;
    if !(0..1 << 24).contains(&sxcnt) {
        return None;
    }
    let subxip = (0..sxcnt)
        .map(|_| xid(field("sxp:")?))
        .collect::<Option<Vec<_>>>()?;
    int(field("rec:")?)?;
    let normal = |x: TransactionId| x >= storage::clog::FIRST_NORMAL_XID;
    if vxid.1 == 0 || db == 0 || !normal(xmin) || !normal(xmax) {
        return None;
    }
    Some(Exported {
        vxid,
        pid,
        db,
        iso,
        read_only,
        snapshot: Snapshot {
            xmin,
            xmax,
            xip,
            subxip,
            suboverflowed,
            curcid: 0,
        },
    })
}

/// `AtEOXact_Snapshot`: the transaction's exported snapshot files go.
pub fn at_eoxact(smgr: &Smgr, files: &RefCell<Vec<String>>) {
    for f in files.borrow_mut().drain(..) {
        let _ = smgr.remove_file(&f);
    }
}

/// `DeleteAllExportedSnapshotFiles`: at startup, what crashed sessions
/// left.
pub fn delete_all(smgr: &Smgr) {
    for (name, _) in smgr.list_dir(DIR).unwrap_or_default() {
        let _ = smgr.remove_file(&format!("{DIR}/{name}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stock_layout() {
        let t = "vxid:3/7\npid:42\ndbid:5\niso:2\nro:1\nxmin:740\nxmax:745\nxcnt:2\nxip:740\nxip:742\nsof:0\nsxcnt:1\nsxp:743\nrec:0\n";
        let e = parse(t).unwrap();
        assert_eq!(
            (e.vxid, e.pid, e.db, e.iso, e.read_only),
            ((3, 7), 42, 5, 2, true)
        );
        assert_eq!(e.snapshot.xip, vec![740, 742]);
        assert_eq!(e.snapshot.subxip, vec![743]);
        assert!(parse(&t.replace("xcnt:2", "xcnt:3")).is_none());
        assert!(parse(&t[..t.len() - 1]).is_none());
        assert!(parse(&t.replace("dbid:5", "dbid:0")).is_none());
    }
}
