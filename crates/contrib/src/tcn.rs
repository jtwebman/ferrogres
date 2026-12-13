//! contrib/tcn (tcn.c): `triggered_change_notification`, an AFTER ROW trigger
//! sending the primary key of the changed row with NOTIFY.

use ext::typoid::{OID, TEXT};
use ext::{Cx, Datum, Function, Library, Registry, Result, TriggerData, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "tcn",
    register: |r: &mut Registry| {
        r.add(
            "triggered_change_notification",
            Function::Trigger(triggered_change_notification),
        )
    },
};

/// `strcpy_quoted`.
fn quoted(r: &mut String, s: &str, q: char) {
    r.push(q);
    for c in s.chars() {
        if c == q {
            r.push(q);
        }
        r.push(c);
    }
    r.push(q);
}

// matches contrib/tcn/tcn.c triggered_change_notification
fn triggered_change_notification(
    cx: &dyn Cx,
    t: &TriggerData,
) -> Result<Option<Vec<Option<Datum>>>> {
    if !t.after() {
        return Err(error!(
            sqlstate::E_R_I_E_TRIGGER_PROTOCOL_VIOLATED,
            "triggered_change_notification: must be called after the change"
        ));
    }
    if !t.for_row() {
        return Err(error!(
            sqlstate::E_R_I_E_TRIGGER_PROTOCOL_VIOLATED,
            "triggered_change_notification: must be called for each row"
        ));
    }
    let operation = if t.insert() {
        'I'
    } else if t.update() {
        'U'
    } else if t.delete() {
        'D'
    } else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "triggered_change_notification: trigger fired by unrecognized operation"
        ));
    };
    if t.args.len() > 1 {
        return Err(error!(
            sqlstate::E_R_I_E_TRIGGER_PROTOCOL_VIOLATED,
            "triggered_change_notification: must not be called with more than one parameter"
        ));
    }
    let channel = t.args.first().map_or("tcn", |s| s.as_str());
    let row = t.new.as_ref().or(t.old.as_ref());
    // the key columns of the valid primary key, in key order
    let keys = cx.query(
        "select a.attname::pg_catalog.text from pg_catalog.pg_index i, \
         pg_catalog.generate_series(0, i.indnkeyatts - 1) g, pg_catalog.pg_attribute a \
         where i.indrelid = $1 and i.indisprimary and i.indisvalid \
         and a.attrelid = i.indrelid and a.attnum = i.indkey[g] order by g",
        &[(OID, Some(Datum::from_oid(t.relid)))],
        true,
        0,
    )?;
    if keys.rows.is_empty() {
        return Err(error!(
            sqlstate::E_R_I_E_TRIGGER_PROTOCOL_VIOLATED,
            "triggered_change_notification: must be called on a table with a primary key"
        ));
    }
    let mut payload = String::new();
    quoted(&mut payload, t.relname, '"');
    payload.push(',');
    payload.push(operation);
    for k in keys.rows {
        let name = String::from_utf8_lossy(k[0].as_ref().unwrap().as_bytes()).into_owned();
        let i = t.fnumber(&name).unwrap();
        payload.push(',');
        quoted(&mut payload, &name, '"');
        payload.push('=');
        let v = match row.and_then(|r| r[i].as_ref()) {
            Some(d) => cx.type_output(t.columns[i].typid, d)?,
            None => String::new(),
        };
        quoted(&mut payload, &v, '\'');
    }
    cx.query(
        "select pg_catalog.pg_notify($1, $2)",
        &[
            (TEXT, Some(Datum::from_bytes(channel.as_bytes()))),
            (TEXT, Some(Datum::from_bytes(payload.as_bytes()))),
        ],
        false,
        0,
    )?;
    Ok(None)
}
