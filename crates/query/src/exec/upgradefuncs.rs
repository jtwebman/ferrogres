//! pg_upgrade's support functions (utils/adt/pg_upgrade_support.c): the
//! "next OID" setters fill the session's [`storage::BinaryUpgrade`], which
//! the CREATE paths in the catalog crate consume.

use super::funcs::{FnCx, Native};
use super::typeio::Env;
use errors::{Result, error, sqlstate};
use std::cell::Cell;
use std::rc::Rc;
use storage::{BinaryUpgrade, Oid};
use types::Datum;

/// `CHECK_IS_BINARY_UPGRADE`: the session's pending values.
fn check<'b>(cx: &FnCx<'_, 'b>) -> Result<(Env<'b>, Rc<BinaryUpgrade>)> {
    let env = cx.env()?;
    match env.xact.binary_upgrade() {
        Some(b) => Ok((env, b)),
        None => Err(error!(
            sqlstate::CANT_CHANGE_RUNTIME_PARAM,
            "function can only be called when server is in binary upgrade mode"
        )),
    }
}

fn set_oid(
    cx: &FnCx,
    a: &[Option<Datum>],
    f: fn(&BinaryUpgrade) -> &Cell<Oid>,
) -> Result<Option<Datum>> {
    let (_, b) = check(cx)?;
    f(&b).set(a[0].as_ref().map_or(0, Datum::as_oid));
    Ok(None)
}

fn text(a: &Option<Datum>) -> Option<String> {
    a.as_ref()
        .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned())
}

/// `elog(ERROR, "null argument to %s is not allowed")`.
fn null_arg(f: &str) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "null argument to %s is not allowed", f
    )
}

/// `get_subscription_oid(name, false)`.
fn subscription(cx: &FnCx, name: &str) -> Result<Oid> {
    (cx.io.cat.subscription_by_name(name).map(|s| s.oid)).ok_or_else(|| {
        error!(
            sqlstate::UNDEFINED_OBJECT,
            "subscription \"%s\" does not exist", name
        )
    })
}

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::Scalar;
    Some(match prosrc {
        "binary_upgrade_set_next_pg_tablespace_oid" => {
            Scalar(|cx, a| set_oid(cx, a, |b| &b.tablespace))
        }
        "binary_upgrade_set_next_pg_type_oid" => Scalar(|cx, a| set_oid(cx, a, |b| &b.pg_type)),
        "binary_upgrade_set_next_array_pg_type_oid" => {
            Scalar(|cx, a| set_oid(cx, a, |b| &b.array_type))
        }
        "binary_upgrade_set_next_multirange_pg_type_oid" => {
            Scalar(|cx, a| set_oid(cx, a, |b| &b.mrng_type))
        }
        "binary_upgrade_set_next_multirange_array_pg_type_oid" => {
            Scalar(|cx, a| set_oid(cx, a, |b| &b.mrng_array_type))
        }
        "binary_upgrade_set_next_heap_pg_class_oid" => {
            Scalar(|cx, a| set_oid(cx, a, |b| &b.heap_class))
        }
        "binary_upgrade_set_next_heap_relfilenode" => {
            Scalar(|cx, a| set_oid(cx, a, |b| &b.heap_relfilenumber))
        }
        "binary_upgrade_set_next_index_pg_class_oid" => {
            Scalar(|cx, a| set_oid(cx, a, |b| &b.index_class))
        }
        "binary_upgrade_set_next_index_relfilenode" => {
            Scalar(|cx, a| set_oid(cx, a, |b| &b.index_relfilenumber))
        }
        "binary_upgrade_set_next_toast_pg_class_oid" => {
            Scalar(|cx, a| set_oid(cx, a, |b| &b.toast_class))
        }
        "binary_upgrade_set_next_toast_relfilenode" => {
            Scalar(|cx, a| set_oid(cx, a, |b| &b.toast_relfilenumber))
        }
        "binary_upgrade_set_next_pg_enum_oid" => Scalar(|cx, a| set_oid(cx, a, |b| &b.pg_enum)),
        "binary_upgrade_set_next_pg_authid_oid" => Scalar(|cx, a| set_oid(cx, a, |b| &b.authid)),
        "binary_upgrade_set_record_init_privs" => Scalar(|cx, a| {
            let (_, b) = check(cx)?;
            b.record_init_privs
                .set(a[0].as_ref().is_some_and(Datum::as_bool));
            Ok(None)
        }),
        "binary_upgrade_set_next_attribute_versions" => Scalar(|cx, a| {
            let (_, b) = check(cx)?;
            let Some(arr) = &a[0] else { return Ok(None) };
            // pg_lsn: 8 bytes, by value
            let e = types::array::Elem {
                typ: 3220,
                len: 8,
                byval: true,
                align: b'd',
                delim: b',',
            };
            let elems = types::array::Array::decode(arr.as_bytes(), &e)?.items;
            if elems.iter().any(Option::is_none) {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "null attribute version value is not allowed"
                ));
            }
            let v = elems.into_iter().flatten().map(|d| d.as_i64() as u64);
            *b.attribute_versions.borrow_mut() = Some(v.collect());
            Ok(None)
        }),
        "binary_upgrade_set_missing_value" => Scalar(|cx, a| {
            let (env, _) = check(cx)?;
            let (Some(relid), Some(attname), Some(value)) = (&a[0], text(&a[1]), text(&a[2]))
            else {
                return Ok(None);
            };
            let relid = relid.as_oid();
            let cat = cx.io.cat;
            let Some(att) = cat.attribute_by_name(relid, &attname) else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for attribute %s of relation %u",
                    attname.as_str(),
                    relid
                ));
            };
            // array_in(value, atttypid, atttypmod)
            let arrtype = cat.typ(att.atttypid).map_or(0, |t| t.typarray);
            let missing = super::typeio::input(cx.io, arrtype, &value, att.atttypmod)?;
            let cat = cat.set_attr_missing(env.xact, relid, &attname, missing)?;
            env.session.set_catalog(std::sync::Arc::new(cat));
            Ok(None)
        }),
        "binary_upgrade_create_empty_extension" => Scalar(|cx, a| {
            let (env, _) = check(cx)?;
            let (Some(name), Some(schema), Some(reloc), Some(version)) =
                (text(&a[0]), text(&a[1]), &a[2], text(&a[3]))
            else {
                return Err(null_arg("binary_upgrade_create_empty_extension"));
            };
            let cat = cx.io.cat;
            let nsp = cat.get_namespace_oid(&schema, false)?.unwrap_or(0);
            let mut required = Vec::new();
            if let Some(arr) = &a[6] {
                let e = super::typeio::elem_info(cat, 25)?;
                for r in types::array::Array::decode(arr.as_bytes(), &e)?
                    .items
                    .into_iter()
                    .flatten()
                {
                    let r = String::from_utf8_lossy(r.as_bytes()).into_owned();
                    let Some(ext) = cat.extension_by_name(&r) else {
                        return Err(error!(
                            sqlstate::UNDEFINED_OBJECT,
                            "extension \"%s\" does not exist",
                            r.as_str()
                        ));
                    };
                    required.push(ext.oid);
                }
            }
            let row = catalog::PgExtension {
                oid: 0,
                extname: name,
                extowner: env.role,
                extnamespace: nsp,
                extrelocatable: reloc.as_bool(),
                extversion: version,
            };
            let (id, cat) = cat.extension_insert(env.xact, &row, &required)?;
            env.xact.command_counter_increment()?;
            let cat = cat.extension_set_config(env.xact, id, a[4].clone(), a[5].clone())?;
            env.session.set_catalog(std::sync::Arc::new(cat));
            Ok(None)
        }),
        "binary_upgrade_add_sub_rel_state" => Scalar(|cx, a| {
            let (env, _) = check(cx)?;
            let (Some(subname), Some(relid), Some(state)) = (text(&a[0]), &a[1], &a[2]) else {
                return Err(null_arg("binary_upgrade_add_sub_rel_state"));
            };
            let subid = subscription(cx, &subname)?;
            let relid = relid.as_oid();
            if cx.io.cat.rel(relid).is_none() {
                return Err(error!(
                    sqlstate::UNDEFINED_TABLE,
                    "could not open relation with OID %u", relid
                ));
            }
            let lsn = a[3].as_ref().map(Datum::as_i64);
            let cat = cx
                .io
                .cat
                .sub_rel_set(env.xact, subid, relid, state.as_char(), lsn)?;
            env.session.set_catalog(std::sync::Arc::new(cat));
            Ok(None)
        }),
        "binary_upgrade_replorigin_advance" => Scalar(|cx, a| {
            let (env, _) = check(cx)?;
            let Some(subname) = text(&a[0]) else {
                return Err(null_arg("binary_upgrade_replorigin_advance"));
            };
            let subid = subscription(cx, &subname)?;
            let name = format!("pg_{subid}");
            let id = super::originfuncs::by_name(cx, &name, false)?.unwrap_or(0);
            let remote = a[1].as_ref().map_or(0, |d| d.as_i64() as u64);
            env.xact
                .cluster()
                .origin_advance_logged(id, remote, false)?;
            Ok(None)
        }),
        "binary_upgrade_create_conflict_detection_slot" => Scalar(|cx, _| {
            let (env, _) = check(cx)?;
            let max = env.guc.guc().int("max_replication_slots").max(0) as usize;
            env.xact.cluster().create_conflict_slot(max, 0)?;
            Ok(None)
        }),
        "binary_upgrade_check_logical_slot_pending_wal" => Scalar(|cx, a| {
            check(cx)?;
            super::logicalfuncs::pending_wal(cx, a)
        }),
        _ => return None,
    })
}
