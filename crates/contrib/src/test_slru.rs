//! src/test/modules/test_slru: the multixact functions
//! (`test_create_multixact`, `test_read_multixact`). The raw SLRU page
//! functions (`test_slru_page_*`) need direct access to a module-owned
//! SLRU, which the extension API doesn't give: they raise an error
//! (DEVIATIONS.md).

use ext::{Cx, Datum, Function, Library, Registry, Result, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "test_slru",
    register: |r: &mut Registry| {
        r.add("test_create_multixact", Function::WithCx(create_multixact));
        r.add("test_read_multixact", Function::WithCx(read_multixact));
        for sym in [
            "test_slru_page_write",
            "test_slru_page_writeall",
            "test_slru_page_sync",
            "test_slru_page_read",
            "test_slru_page_readonly",
            "test_slru_page_exists",
            "test_slru_page_delete",
            "test_slru_page_truncate",
            "test_slru_delete_all",
        ] {
            r.add(sym, Function::WithCx(unsupported));
        }
    },
};

const FOR_SHARE: u8 = 1;
const UPDATE: u8 = 5;

// matches test_multixact.c test_create_multixact: two members, the current
// xid updating and sharing
fn create_multixact(cx: &dyn Cx, _: &[Option<Datum>]) -> Result<Option<Datum>> {
    let xid = cx.current_xid()?;
    let id = cx.multixact_create(&[(xid, UPDATE), (xid, FOR_SHARE)])?;
    Ok(Some(Datum::from_word(id as u64)))
}

// matches test_multixact.c test_read_multixact
fn read_multixact(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let id = a[0].as_ref().unwrap().as_i32() as u32;
    if cx.multixact_members(id)?.is_empty() {
        return Err(error!(sqlstate::INTERNAL_ERROR, "MultiXactId not found"));
    }
    Ok(None)
}

fn unsupported(_: &dyn Cx, _: &[Option<Datum>]) -> Result<Option<Datum>> {
    Err(error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "test_slru's SLRU page functions are not supported"
    ))
}
