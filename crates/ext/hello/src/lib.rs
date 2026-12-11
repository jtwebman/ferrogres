//! An out-of-tree-style extension on the public API ([`ext`]): one strict
//! function and one parameter. Its SQL script would say
//! `CREATE FUNCTION hello_add_one(int4) RETURNS int4
//! AS 'MODULE_PATHNAME', 'hello_add_one' LANGUAGE C STRICT`.

use ext::hooks::{GucContext, GucDef, GucKind, GucUnit};
use ext::{Datum, Function, Library, Registry, Result};

pub const LIBRARY: Library = Library {
    name: "hello",
    register,
};

static STEP: GucDef = GucDef {
    name: "hello.step",
    short_desc: "An example parameter.",
    long_desc: None,
    context: GucContext::Userset,
    unit: GucUnit::None,
    flags: 0,
    kind: GucKind::Int {
        boot: 1,
        min: 0,
        max: 100,
    },
};

fn register(r: &mut Registry) {
    r.add("hello_add_one", Function::Strict(add_one));
    r.guc(&STEP);
    r.reserve_guc_prefix("hello");
}

fn add_one(args: &[Datum]) -> Result<Datum> {
    Ok(Datum::from_i32(args[0].as_i32().wrapping_add(1)))
}
