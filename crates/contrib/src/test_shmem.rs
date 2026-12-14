//! src/test/modules/test_shmem (test_shmem.c): named shared memory areas
//! allocated at startup (shared_preload_libraries) or after it, on the ext
//! API's shared state: the cluster's "shared memory index" is one
//! [`Index`], with a reserve for areas made after startup.

use ext::hooks::{GucContext, GucDef, GucKind, GucUnit, ServerHook};
use ext::{Cx, Datum, Function, Library, Registry, Result, error, report, sqlstate};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const LIBRARY: Library = Library {
    name: "test_shmem",
    register: |r: &mut Registry| {
        r.guc(&AREA_SIZE);
        r.reserve_guc_prefix("test_shmem");
        r.server_hook(&STARTUP);
        r.add(
            "get_test_shmem_attach_count",
            Function::WithCx(attach_count),
        );
        r.add("test_shmem_register", Function::WithCx(register));
    },
};

/// `sizeof(TestShmemData)`: the initialized flag and the attach count.
const DEFAULT_AREA: i32 = 8;
/// What's left of the segment for after-startup areas.
const AFTER_STARTUP_RESERVE: usize = 100_000;
const MAIN_AREA: &str = "test_shmem area";

// matches test_shmem.c _PG_init
static AREA_SIZE: GucDef = GucDef {
    name: "test_shmem.area_size",
    short_desc: "Size of the shmem area to request.",
    long_desc: None,
    context: GucContext::Userset,
    unit: GucUnit::Byte,
    flags: 0,
    kind: GucKind::Int {
        boot: DEFAULT_AREA,
        min: -1,
        max: 1_000_000,
    },
};

struct Area {
    size: usize,
    initialized: bool,
    /// Made at startup (preloaded): backends inherit it, no attach.
    at_startup: bool,
    data: Vec<u8>,
}

#[derive(Default)]
struct Index {
    areas: HashMap<String, Area>,
    after_startup: usize,
}

type Shared = Arc<Mutex<Index>>;

fn index(cx: &dyn Cx) -> Result<Shared> {
    let st = cx.shared_state("test_shmem", &mut || Arc::new(Mutex::new(Index::default())))?;
    Ok(st.downcast::<Mutex<Index>>().expect("test_shmem's index"))
}

fn area_size(cx: &dyn Cx) -> Result<i64> {
    Ok(cx
        .guc("test_shmem.area_size")?
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_AREA as i64))
}

/// `ShmemRequestInternal` + `InitShmemIndexEntry` + `AttachShmemIndexEntry`
/// for a request of `size` bytes (-1: attach only). Returns whether it made
/// the area; the area stays uninitialized until the caller is done.
fn request(ix: &mut Index, name: &str, size: i64, startup: bool) -> Result<bool> {
    if size == -1 {
        if startup {
            // an ERROR during startup is FATAL
            return Err(report!(
                Fatal,
                sqlstate::INTERNAL_ERROR,
                "SHMEM_ATTACH_UNKNOWN_SIZE cannot be used during startup"
            ));
        }
    } else if size <= 0 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "invalid size %zd for shared memory request for \"%s\"", size, name
        ));
    }
    if let Some(a) = ix.areas.get(name) {
        if !a.initialized {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "cannot attach to shared memory struct \"%s\" because it was not fully initialized",
                name
            ));
        }
        if size != -1 && a.size as i64 != size {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "shared memory struct \"%s\" was created with different size: existing %zu, requested %zd",
                name,
                a.size,
                size
            ));
        }
        return Ok(false);
    }
    if size == -1 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "cannot attach to shared memory struct \"%s\" because it does not exist", name
        ));
    }
    let n = size as usize;
    if !startup {
        if ix.after_startup + n > AFTER_STARTUP_RESERVE {
            return Err(error!(
                sqlstate::OUT_OF_MEMORY,
                "not enough shared memory for data structure \"%s\" (%zd bytes requested)",
                name,
                size
            ));
        }
        ix.after_startup += n;
    }
    ix.areas.insert(
        name.into(),
        Area {
            size: n,
            initialized: false,
            at_startup: startup,
            data: vec![0; n],
        },
    );
    Ok(true)
}

/// The shmem_startup_hook of a preloaded library: allocate and initialize
/// the main area.
struct Startup;
static STARTUP: Startup = Startup;

impl ServerHook for Startup {
    fn startup(&self, cx: &dyn Cx, _: &std::path::Path) -> Result<()> {
        let size = area_size(cx)?;
        let shared = index(cx)?;
        let mut ix = shared.lock().unwrap();
        request(&mut ix, MAIN_AREA, size, true)?;
        ix.areas.get_mut(MAIN_AREA).unwrap().initialized = true;
        Ok(())
    }
}

/// Per-session `attached_or_initialized`.
#[derive(Default)]
struct Attached(bool);

fn attached(cx: &dyn Cx) -> Result<std::rc::Rc<std::cell::RefCell<Attached>>> {
    ext::lang::session_state::<Attached>(cx, "test_shmem")
}

/// The library's callbacks for the main area, run in a session the first
/// time it needs the area: allocate and initialize it, or attach.
fn ensure(cx: &dyn Cx) -> Result<Shared> {
    let shared = index(cx)?;
    let st = attached(cx)?;
    if st.borrow().0 {
        return Ok(shared);
    }
    let size = area_size(cx)?;
    let made = {
        let mut ix = shared.lock().unwrap();
        let made = request(&mut ix, MAIN_AREA, size, false)?;
        if !made {
            let a = ix.areas.get_mut(MAIN_AREA).unwrap();
            // a backend forked after a startup allocation has the pointer
            // already; one attaching later runs the attach callback
            if !a.at_startup {
                let n = count(&a.data) + 1;
                a.data[4..8].copy_from_slice(&n.to_le_bytes());
            }
        }
        made
    };
    if made {
        // test_shmem_init
        // (an error leaves the area uninitialized until the server restarts)
        cx.injection_point_run("test-shmem-init", None)?;
        let mut ix = shared.lock().unwrap();
        let a = ix.areas.get_mut(MAIN_AREA).unwrap();
        a.data[0] = 1;
        a.initialized = true;
    }
    st.borrow_mut().0 = true;
    Ok(shared)
}

fn count(d: &[u8]) -> i32 {
    i32::from_le_bytes(d[4..8].try_into().unwrap())
}

// matches test_shmem.c get_test_shmem_attach_count
fn attach_count(cx: &dyn Cx, _: &[Option<Datum>]) -> Result<Option<Datum>> {
    let shared = ensure(cx)?;
    let ix = shared.lock().unwrap();
    Ok(Some(Datum::from_i32(count(&ix.areas[MAIN_AREA].data))))
}

// matches test_shmem.c test_shmem_register
fn register(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let name = String::from_utf8_lossy(a[0].as_ref().unwrap().as_bytes()).into_owned();
    let (size, new) = (
        a[1].as_ref().unwrap().as_i64(),
        a[2].as_ref().unwrap().as_i32(),
    );
    let shared = index(cx)?;
    let mut ix = shared.lock().unwrap();
    request(&mut ix, &name, size, false)?;
    let area = ix.areas.get_mut(&name).unwrap();
    area.initialized = true;
    if area.data.len() < 4 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "could not attach to shared memory"
        ));
    }
    let old = i32::from_le_bytes(area.data[..4].try_into().unwrap());
    area.data[..4].copy_from_slice(&new.to_le_bytes());
    Ok(Some(Datum::from_i32(old)))
}
