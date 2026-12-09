//! contrib/lo/lo.c: the `lo_manage` trigger (unlinks large objects a row
//! stops referencing).

use ext::old::{Cx, Function, Library, Registry, Result, TriggerData, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "lo",
    register: |r: &mut Registry| r.add("lo_manage", Function::Trigger(lo_manage)),
};

type Row = Vec<Option<ext::old::Datum>>;

fn text(cx: &dyn Cx, t: &TriggerData, row: &Row, i: usize) -> Result<Option<String>> {
    (row[i].as_ref())
        .map(|d| cx.type_output(t.columns[i].typid, d))
        .transpose()
}

fn lo_manage(cx: &dyn Cx, t: &TriggerData) -> Result<Option<Row>> {
    let name = t.name;
    if !t.for_row() {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "%s: must be fired for row", name
        ));
    }
    let Some(arg) = t.args.first() else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "%s: no column name provided in the trigger definition", name
        ));
    };
    let ret = if t.update() {
        t.new.clone()
    } else {
        t.old.clone()
    };
    let Some(attnum) = t.fnumber(arg) else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "%s: column \"%s\" does not exist", name, arg
        ));
    };
    let unlink = |oid: &str| -> Result<()> {
        // atooid
        let n: u32 = oid.parse().unwrap_or(0);
        let sql = format!("select pg_catalog.lo_unlink({n}::pg_catalog.oid)");
        cx.query(&sql, &[], false, 0).map(drop)
    };
    if let (Some(new), Some(old)) = (&t.new, &t.old) {
        let orig = text(cx, t, old, attnum)?;
        let newv = text(cx, t, new, attnum)?;
        if let Some(o) = orig
            && newv.as_deref() != Some(o.as_str())
        {
            unlink(&o)?;
        }
    }
    if t.delete()
        && let Some(old) = &t.old
        && let Some(o) = text(cx, t, old, attnum)?
    {
        unlink(&o)?;
    }
    Ok(ret)
}
