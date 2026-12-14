//! src/test/modules/test_wait_lsn (test_wait_lsn.c): WAIT FOR LSN's
//! waiter registry, for tests only (the `testpl` feature).

use ext::{Cx, Datum, Function, Library, Registry, Result};

pub const LIBRARY: Library = Library {
    name: "test_wait_lsn",
    register: |r: &mut Registry| {
        r.add("test_wait_lsn_wakeup", Function::WithCx(wakeup));
        r.add(
            "test_wait_lsn_waiter_is_registered",
            Function::WithCx(registered),
        );
    },
};

type Args<'a> = &'a [Option<Datum>];

fn text(a: Args, i: usize) -> String {
    String::from_utf8_lossy(a[i].as_ref().unwrap().as_bytes()).into_owned()
}

fn lsn(a: Args, i: usize) -> u64 {
    a[i].as_ref().unwrap().as_i64() as u64
}

fn wakeup(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    cx.wait_lsn_wakeup(&text(a, 0), lsn(a, 1))?;
    Ok(None)
}

fn registered(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let pid = a[0].as_ref().unwrap().as_i32();
    Ok(Some(Datum::from_bool(cx.wait_lsn_registered(
        pid,
        &text(a, 1),
        lsn(a, 2),
    )?)))
}
