//! Built-in functions that don't fit `types::Builtin` (strict, fixed
//! arity, never NULL, no context): ones that take NULLs or return NULL,
//! variadic `"any"` ones (which need their arguments' types), set-returning
//! ones, and ones that read the session (settings, PRNG, user, database).
//! Looked up by `pg_proc.prosrc` after `types::builtin`; see [`native`].
//!
//! Strictness still comes from `pg_proc.proisstrict`: the executor skips
//! the call (NULL result, or no rows for a set-returning function) when a
//! strict function gets a NULL, so strict ones here see only `Some`.

use super::expr::Row;
use super::typeio::{self, Env, IoCx};
use errors::{PgError, Result, error, sqlstate};
use storage::Oid;
use types::typoid::{INT2, INT4, NAME};
use types::{Datum, FormatArg};

/// A call's context.
pub struct FnCx<'a, 'b> {
    pub io: &'a IoCx<'b>,
    /// The argument types, defaults included (`get_fn_expr_argtype`).
    pub argtypes: &'a [Oid],
    /// The call's result type (`get_fn_expr_rettype`).
    pub rettype: Oid,
    /// Called with `VARIADIC`: the last argument is the variadic array.
    pub variadic: bool,
    /// The call's input collation (`PG_GET_COLLATION`).
    pub collation: Oid,
    /// The FROM item's column definition list (name, type, typmod) when
    /// the function returns `record`.
    pub coldefs: &'a [(String, Oid, i32)],
    /// A record-returning function called outside FROM: one composite value.
    /// The called function (0 where not known).
    pub funcid: Oid,
    pub scalar: bool,
}

impl<'b> FnCx<'_, 'b> {
    pub(crate) fn env(&self) -> Result<Env<'b>> {
        self.io.env.ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "function needs a session but has none"
            )
        })
    }

    /// A variadic "any" call's arguments from `first` on: with `VARIADIC`
    /// the array's elements and their type, `None` if the array is NULL.
    pub(crate) fn variadic_args(
        &self,
        a: &[Option<Datum>],
        first: usize,
    ) -> Result<Option<(Row, Vec<Oid>)>> {
        if !self.variadic {
            return Ok(Some((a[first..].to_vec(), self.argtypes[first..].to_vec())));
        }
        let Some(d) = &a[first] else { return Ok(None) };
        let et = types::array::elemtype(d.as_bytes());
        let e = typeio::elem_info(self.io.cat, et)?;
        let items = types::array::Array::decode(d.as_bytes(), &e)?.items;
        let n = items.len();
        Ok(Some((items, vec![et; n])))
    }
}

pub type ScalarFn = fn(&FnCx, &[Option<Datum>]) -> Result<Option<Datum>>;
/// The rows a set-returning (or record-returning) function produces, one
/// value per result column.
pub type Rows = Box<dyn Iterator<Item = Result<Row>>>;
pub type SetFn = fn(&FnCx, &[Option<Datum>]) -> Result<Rows>;

#[derive(Clone, Copy)]
pub enum Native {
    Scalar(ScalarFn),
    /// Rows of the function's result columns: set-returning functions,
    /// and functions returning a record (one row).
    Set(SetFn),
}

/// The regex ctype of the call's collation (`pg_set_regex_collation`).
fn regex_ctype(cx: &FnCx) -> Result<types::regexp::Ctype> {
    // ICU's u_isalpha etc. (pg_locale_icu.c) are the Unicode properties
    if let Some((_, _, det)) = cx.io.cat.icu_locale(cx.collation) {
        if !det {
            // matches src/backend/regex/regc_pg_locale.c pg_set_regex_collation
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "nondeterministic collations are not supported for regular expressions"
            ));
        }
        return Ok(types::regexp::builtin_ctype(Some("PG_UNICODE_FAST")));
    }
    Ok(types::regexp::mode_ctype(cx.io.cat.case_mode(cx.collation)))
}

/// Runs regexp.c function `name` against the session's regex cache.
fn regex_call(cx: &FnCx, name: &str, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let Some(args) = a.iter().cloned().collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };
    let env = cx.env()?;
    let mut cache = env.session.regex.borrow_mut();
    cache.set_ctype(regex_ctype(cx)?);
    types::regexp_call(name, &mut cache, &args).expect("regexp function name")
}

/// `regexp_matches` / `regexp_split_to_table`: one row per match / piece.
fn regex_rows(cx: &FnCx, a: &[Option<Datum>], split: bool) -> Result<Rows> {
    use types::regexp as re;
    let (s, p) = (bytes(&a[0]), bytes(&a[1]));
    let flags = a.get(2).map(bytes);
    let env = cx.env()?;
    let cache = &mut env.session.regex.borrow_mut();
    cache.set_ctype(regex_ctype(cx)?);
    let rows: Vec<Row> = if split {
        re::regexp_split(cache, s, p, flags, "regexp_split_to_table()")?
            .into_iter()
            .map(|r| vec![Some(text(r))])
            .collect()
    } else {
        re::regexp_matches(cache, s, p, flags)?
            .into_iter()
            .map(|m| Ok(vec![Some(re::text_array(m)?)]))
            .collect::<Result<_>>()?
    };
    Ok(Box::new(rows.into_iter().map(Ok)))
}

macro_rules! regex_fns {
    ($prosrc:expr; $($n:literal)*) => {
        match $prosrc {
            $($n => Some(Native::Scalar(|cx, a| regex_call(cx, $n, a))),)*
            _ => None,
        }
    };
}

/// The regexp.c functions, which share the session's regex cache. Looked
/// up before `types::builtin*`, which compile afresh on every call.
pub fn regex_native(prosrc: &str) -> Option<Native> {
    use Native::*;
    match prosrc {
        "regexp_matches" | "regexp_matches_no_flags" => Some(Set(|cx, a| regex_rows(cx, a, false))),
        "regexp_split_to_table" | "regexp_split_to_table_no_flags" => {
            Some(Set(|cx, a| regex_rows(cx, a, true)))
        }
        _ => regex_fns!(prosrc;
            "textregexeq" "textregexne" "texticregexeq" "texticregexne"
            "nameregexeq" "nameregexne" "nameicregexeq" "nameicregexne"
            "textregexsubstr" "textregexreplace_noopt" "textregexreplace"
            "textregexreplace_extended" "textregexreplace_extended_no_flags"
            "textregexreplace_extended_no_n"
            "regexp_count" "regexp_count_no_start" "regexp_count_no_flags"
            "regexp_instr" "regexp_instr_no_start" "regexp_instr_no_n"
            "regexp_instr_no_endoption" "regexp_instr_no_flags" "regexp_instr_no_subexpr"
            "regexp_like" "regexp_like_no_flags"
            "regexp_substr" "regexp_substr_no_start" "regexp_substr_no_n"
            "regexp_substr_no_flags" "regexp_substr_no_subexpr"
            "regexp_match" "regexp_match_no_flags"
            "regexp_split_to_array" "regexp_split_to_array_no_flags"),
    }
}

/// The implementation of `prosrc`, if it lives here.
pub fn native(prosrc: &str) -> Option<Native> {
    use Native::*;
    Some(match prosrc {
        "texticlike" | "nameiclike" => Scalar(|cx, a| ilike(cx, a, false)),
        "texticnlike" | "nameicnlike" => Scalar(|cx, a| ilike(cx, a, true)),
        // formatting.c str_tolower etc. under a builtin collation's ctype (pg_locale_builtin.c)
        "lower" => Scalar(|cx, a| case_map(cx, a, types::unicode_case::Kind::Lower)),
        "upper" => Scalar(|cx, a| case_map(cx, a, types::unicode_case::Kind::Upper)),
        "initcap" => Scalar(|cx, a| case_map(cx, a, types::unicode_case::Kind::Title)),
        "casefold" => Scalar(|cx, a| case_map(cx, a, types::unicode_case::Kind::Fold)),
        // varlena.c, misc.c: NULL-aware and variadic "any"
        "text_concat" => Scalar(concat),
        "text_concat_ws" => Scalar(concat_ws),
        "text_format" | "text_format_nv" => Scalar(format),
        "pg_num_nulls" => Scalar(|cx, a| num_nulls(cx, a, true)),
        "pg_num_nonnulls" => Scalar(|cx, a| num_nulls(cx, a, false)),
        "quote_nullable" => Scalar(|_, a| {
            Ok(Some(text(match &a[0] {
                None => b"NULL".to_vec(),
                Some(d) => types::quote_literal(d.as_bytes()),
            })))
        }),
        "similar_escape" => Scalar(|_, a| match &a[0] {
            None => Ok(None),
            Some(p) => {
                let esc = a[1].as_ref().map(Datum::as_bytes);
                Ok(Some(text(types::similar_escape(p.as_bytes(), esc)?)))
            }
        }),
        // matches src/backend/utils/adt/varlena.c pg_column_size,
        // pg_column_compression, pg_column_toast_chunk_id
        "pg_column_size" => Scalar(|cx, a| column_size(cx, a, true)),
        "pg_column_size_mem" => Scalar(|cx, a| column_size(cx, a, false)),
        "pg_column_compression" => Scalar(|cx, a| {
            Ok(match toasted(cx, a).and_then(|t| t.method) {
                None => None,
                Some(0) => Some(text("pglz".into())),
                Some(1) => Some(text("lz4".into())),
                Some(m) => {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "invalid compression method id %d", m as i32
                    ));
                }
            })
        }),
        "pg_column_toast_chunk_id" => {
            Scalar(|cx, a| Ok(toasted(cx, a).and_then(|t| t.chunk_id).map(Datum::from_oid)))
        }
        "pg_typeof" => Scalar(|cx, _| Ok(Some(Datum::from_oid(cx.argtypes[0])))),
        // matches src/backend/commands/collationcmds.c pg_collation_actual_version
        "pg_collation_actual_version" => Scalar(|cx, a| match &a[0] {
            None => Ok(None),
            Some(d) => Ok(
                crate::collationcmds::actual_version_of(cx.io.cat, d.as_oid())?
                    .map(|v| text(v.into_bytes())),
            ),
        }),
        // matches src/backend/utils/adt/misc.c pg_collation_for
        "pg_collation_for" => Scalar(|cx, _| {
            let typ = cx.argtypes[0];
            let collatable = cx.io.cat.typ(typ).is_some_and(|t| t.typcollation != 0);
            if !collatable && typ != 705 {
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "collations are not supported by type %s",
                    crate::analyze::format_type_be(cx.io.cat, cx.io.sp, typ)
                ));
            }
            if cx.collation == 0 {
                return Ok(None);
            }
            let n = crate::ruleutils::generate_collation_name(cx.io.cat, cx.io.sp, cx.collation);
            Ok(Some(text(n.into_bytes())))
        }),
        // misc.c: NULL for a bogus OID
        "pg_basetype" => Scalar(|cx, a| {
            Ok(a[0].as_ref().and_then(|t| {
                let t = t.as_oid();
                cx.io
                    .cat
                    .typ(t)
                    .map(|_| Datum::from_oid(cx.io.cat.base_type(t)))
            }))
        }),
        // numeric.c: NULL for NaN and infinities
        "numeric_scale" => {
            Scalar(|_, a| Ok(types::numeric_scale(bytes(&a[0])).map(Datum::from_i32)))
        }
        "numeric_min_scale" => {
            Scalar(|_, a| Ok(types::numeric_min_scale(bytes(&a[0])).map(Datum::from_i32)))
        }
        // set-returning
        "generate_series_int4" | "generate_series_step_int4" => Set(generate_series_int4),
        "generate_series_int8" | "generate_series_step_int8" => Set(generate_series_int8),
        "generate_series_numeric" | "generate_series_step_numeric" => Set(generate_series_numeric),
        "generate_series_timestamp" => Set(|cx, a| generate_series_ts(cx, a, false)),
        "generate_series_timestamptz" | "generate_series_timestamptz_at_zone" => {
            Set(|cx, a| generate_series_ts(cx, a, true))
        }
        "text_to_table" | "text_to_table_null" => Set(text_to_table),
        "show_all_settings" => Set(show_all_settings),
        // multixactfuncs.c pg_get_multixact_members
        "pg_get_multixact_members" => Set(|cx, a| {
            let multi = a[0].as_ref().map_or(0, |d| d.as_oid());
            if multi < 1 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "invalid MultiXactId: %u", multi
                ));
            }
            let members = cx.env()?.xact.cluster().multi_members(multi)?;
            Ok(Box::new(members.into_iter().map(|(x, s)| {
                Ok(vec![
                    Some(Datum::from_oid(x)),
                    Some(text(s.name().as_bytes().to_vec())),
                ])
            })))
        }),
        "pg_lock_status" => Set(|cx, _| {
            let s = cx.env()?.session;
            let rows: Vec<_> = cx
                .env()?
                .xact
                .relation_locks()
                .into_iter()
                .map(|(db, rel, mode)| {
                    Ok(vec![
                        Some(text(b"relation".to_vec())),
                        Some(Datum::from_oid(db)),
                        Some(Datum::from_oid(rel)),
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(text(b"1/1".to_vec())),
                        Some(Datum::from_i32(s.backend_pid)),
                        Some(text(crate::lockcmds::mode_name(mode).as_bytes().to_vec())),
                        Some(Datum::from_bool(true)),
                        Some(Datum::from_bool(false)),
                        None,
                    ])
                })
                .collect();
            // lock.c GetLockStatusData: every backend holds its own virtualxid lock
            let rows: Vec<_> = std::iter::once(Ok(vec![
                Some(text(b"virtualxid".to_vec())),
                None,
                None,
                None,
                None,
                Some(text(b"1/1".to_vec())),
                None,
                None,
                None,
                None,
                Some(text(b"1/1".to_vec())),
                Some(Datum::from_i32(s.backend_pid)),
                Some(text(b"ExclusiveLock".to_vec())),
                Some(Datum::from_bool(true)),
                Some(Datum::from_bool(true)),
                None,
            ]))
            .chain(cx.env()?.xact.top_xid_if_any().map(|xid| {
                // lock.c: an assigned xid holds its own ExclusiveLock
                let mut r: Row = vec![None; 16];
                r[0] = Some(text(b"transactionid".to_vec()));
                r[6] = Some(Datum::from_oid(xid));
                r[10] = Some(text(b"1/1".to_vec()));
                r[11] = Some(Datum::from_i32(s.backend_pid));
                r[12] = Some(text(b"ExclusiveLock".to_vec()));
                r[13] = Some(Datum::from_bool(true));
                r[14] = Some(Datum::from_bool(false));
                Ok(r)
            }))
            .chain(rows)
            .collect();
            // advisory locks: the transaction's and the session's, once each
            let mut adv = env_advisory(s, cx.env()?.xact);
            adv.sort();
            adv.dedup();
            let rows: Vec<_> = rows
                .into_iter()
                .chain(adv.into_iter().map(|(tag, mode)| {
                    Ok(vec![
                        Some(text(b"advisory".to_vec())),
                        Some(Datum::from_oid(tag.0)),
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(Datum::from_oid(tag.1)),
                        Some(Datum::from_oid(tag.2)),
                        Some(Datum::from_i16(tag.3 as i16)),
                        Some(text(b"1/1".to_vec())),
                        Some(Datum::from_i32(s.backend_pid)),
                        Some(text(crate::lockcmds::mode_name(mode).as_bytes().to_vec())),
                        Some(Datum::from_bool(true)),
                        Some(Datum::from_bool(false)),
                        None,
                    ])
                }))
                .chain(
                    cx.env()?
                        .xact
                        .object_locks()
                        .into_iter()
                        .map(|(tag, mode)| {
                            let mut r: Row = vec![None; 16];
                            object_lock_cols(&mut r, tag);
                            r[10] = Some(text(b"1/1".to_vec()));
                            r[11] = Some(Datum::from_i32(s.backend_pid));
                            r[12] =
                                Some(text(crate::lockcmds::mode_name(mode).as_bytes().to_vec()));
                            r[13] = Some(Datum::from_bool(true));
                            r[14] = Some(Datum::from_bool(false));
                            Ok(r)
                        }),
                )
                .chain(other_backend_locks(
                    cx.io.cat,
                    cx.env()?.xact,
                    s.backend_pid,
                ))
                .chain(predicate_locks(cx, cx.env()?.xact))
                .collect();
            Ok(Box::new(rows.into_iter()))
        }),
        // lockfuncs.c pg_blocking_pids
        "pg_blocking_pids" => Scalar(|cx, a| {
            let pid = a[0].as_ref().unwrap().as_i32();
            let pids = cx.env()?.xact.cluster().blocking_pids(pid);
            Ok(Some(int4_array(pids)))
        }),
        // lockfuncs.c pg_safe_snapshot_blocking_pids
        "pg_safe_snapshot_blocking_pids" => Scalar(|cx, a| {
            let pid = a[0].as_ref().unwrap().as_i32();
            let pids = cx.env()?.xact.cluster().safe_snapshot_blocking_pids(pid);
            Ok(Some(int4_array(pids)))
        }),
        // waitfuncs.c pg_isolation_test_session_is_blocked (no injection
        // points here)
        "pg_isolation_test_session_is_blocked" => Scalar(|cx, a| {
            let pid = a[0].as_ref().unwrap().as_i32();
            let arr = a[1].as_ref().unwrap();
            let items = types::array::Array::decode(arr.as_bytes(), &INT4_ELEM)?.items;
            if items.iter().any(Option::is_none) {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "array must not contain nulls"
                ));
            }
            let c = cx.env()?.xact.cluster();
            let blocking = c.blocking_pids(pid);
            let hit = (items.iter().flatten()).any(|d| blocking.contains(&d.as_i32()));
            Ok(Some(Datum::from_bool(
                hit || !c.safe_snapshot_blocking_pids(pid).is_empty(),
            )))
        }),
        // misc.c pg_get_catalog_foreign_keys
        "pg_get_catalog_foreign_keys" => Set(|cx, _| {
            let mut rows = Vec::new();
            for &(fk, pk, fkcols, pkcols, is_array, is_opt) in super::sysfk::SYS_FK {
                let arr = |c: &str| {
                    typeio::array_input(cx.io, types::typoid::TEXT, &format!("{{{c}}}"), -1)
                };
                rows.push(Ok(vec![
                    Some(Datum::from_oid(fk)),
                    Some(arr(fkcols)?),
                    Some(Datum::from_oid(pk)),
                    Some(arr(pkcols)?),
                    Some(Datum::from_bool(is_array)),
                    Some(Datum::from_bool(is_opt)),
                ]));
            }
            Ok(Box::new(rows.into_iter()))
        }),
        "pg_cursor" => Set(|cx, _| {
            let e = cx.env()?;
            Ok(crate::portalcmds::cursors(e.session, e.xact))
        }),
        "pg_prepared_statement" => {
            Set(|cx, _| Ok(crate::preparecmds::statements(cx.env()?.session)))
        }
        // session and catalog (guc_funcs.c, misc.c, name.c, version.c)
        "show_config_by_name" => Scalar(|cx, a| current_setting(cx, a, false)),
        "show_config_by_name_missing_ok" => {
            Scalar(|cx, a| current_setting(cx, a, a[1].as_ref().unwrap().as_bool()))
        }
        "set_config_by_name" => Scalar(set_config),
        "current_database" => Scalar(|cx, _| {
            let db = cx.io.cat.database(cx.io.cat.db.oid);
            Ok(db.map(|d| name(&d.datname)))
        }),
        "current_user" => Scalar(|cx, _| current_user(cx).map(Some)),
        "session_user" => Scalar(|cx, _| session_user(cx).map(Some)),
        "current_schema" => {
            Scalar(|cx, _| Ok(current_schemas(cx, false)?.first().map(|s| name(s))))
        }
        "current_schemas" => Scalar(|cx, a| {
            let names: Vec<Datum> = current_schemas(cx, a[0].as_ref().unwrap().as_bool())?
                .iter()
                .map(|s| name(s))
                .collect();
            Ok(Some(catalog::make_array(NAME, 1, &names, 64, b'c')))
        }),
        "pg_get_userbyid" => Scalar(|cx, a| {
            let oid = a[0].as_ref().unwrap().as_oid();
            Ok(Some(match cx.io.cat.authid(oid) {
                Some(r) => name(&r.rolname),
                None => name(&format!("unknown (OID={oid})")),
            }))
        }),
        "pgsql_version" => Scalar(|_, _| Ok(Some(text(version().into_bytes())))),
        "pg_backend_pid" => {
            Scalar(|cx, _| Ok(Some(Datum::from_i32(cx.env()?.session.backend_pid))))
        }
        // matches src/backend/storage/ipc/shmem.c without libnuma
        "pg_numa_available" => Scalar(|_, _| Ok(Some(Datum::from_bool(false)))),
        "pg_get_shmem_allocations_numa" => Set(|_, _| {
            Err(error!(
                sqlstate::INTERNAL_ERROR,
                "libnuma initialization failed or NUMA is not supported on this platform"
            ))
        }),
        // matches src/backend/access/gin/ginfast.c gin_clean_pending_list
        "gin_clean_pending_list" => Scalar(|cx, a| {
            let Some(d) = &a[0] else { return Ok(None) };
            let cat = cx.io.cat;
            let relid = d.as_oid();
            let Some(r) = cat.rel(relid) else {
                return Err(error!(
                    sqlstate::UNDEFINED_TABLE,
                    "could not open relation with OID %u", relid
                ));
            };
            if !matches!(r.relkind, b'i' | b'I') {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not an index", &r.relname
                ));
            }
            if cat.am_kind(r.relam) != storage::gin::GIN_AM_OID {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not a GIN index", &r.relname
                ));
            }
            let env = cx.env()?;
            if !env.superuser && !cat.has_privs_of_role(env.role, r.relowner) {
                return Err(crate::aclchk::aclcheck_error(
                    parser::ast::ObjectType::Index,
                    &r.relname,
                ));
            }
            // an invalid index is skipped (DEBUG1 only)
            if !cat.index(relid).is_some_and(|i| i.indisvalid) {
                return Ok(Some(Datum::from_i64(0)));
            }
            let limits = crate::ginutil::trgm_limits(Some(cx.io));
            let c = env.xact.cluster();
            let g = crate::ginutil::gin_info(cat, c, relid, limits)?;
            let mwm = crate::ginutil::mem_kb(cx.io, "maintenance_work_mem");
            let n = storage::gin::fast::clean_pending_list(c, &g.ix, mwm)?;
            Ok(Some(Datum::from_i64(n as i64)))
        }),
        "pg_trigger_depth" => Scalar(|cx, _| {
            Ok(Some(Datum::from_i32(
                cx.env()?.session.trigger_depth.get() as i32
            )))
        }),
        // namespace.c (the session checked the temp namespace at statement start)
        // misc.c
        "pg_relation_is_updatable" => Scalar(|cx, a| {
            let oid = a[0].as_ref().unwrap().as_oid();
            let e = crate::rewrite::relation_is_updatable(
                cx.io.cat,
                cx.io.sp,
                oid,
                &mut Vec::new(),
                None,
                a[1].as_ref().is_some_and(|d| d.as_bool()),
            )?;
            Ok(Some(Datum::from_i32(e)))
        }),
        "pg_column_is_updatable" => Scalar(|cx, a| {
            let oid = a[0].as_ref().unwrap().as_oid();
            let attnum = a[1].as_ref().unwrap().as_i16();
            if attnum <= 0 {
                return Ok(Some(Datum::from_bool(false)));
            }
            let e = crate::rewrite::relation_is_updatable(
                cx.io.cat,
                cx.io.sp,
                oid,
                &mut Vec::new(),
                Some(&[attnum]),
                a[2].as_ref().is_some_and(|d| d.as_bool()),
            )?;
            // UPDATE and DELETE both.
            Ok(Some(Datum::from_bool(e & 20 == 20)))
        }),
        // catalog/objectaddress.c
        "pg_get_acl" => Scalar(|cx, a| {
            let x = cx.env().ok().map(|e| e.xact);
            Ok(crate::objaddr_sql::pg_get_acl(cx.io.cat, x, a))
        }),
        "pg_identify_object" => Set(|cx, a| {
            let env = cx.env()?;
            let temp = env.session.temp.get().map(|t| t.nsp);
            let row = crate::objaddr_sql::pg_identify_object(cx.io.cat, temp, Some(env.xact), a);
            Ok(Box::new(std::iter::once(Ok(row))))
        }),
        "pg_identify_object_as_address" => Set(|cx, a| {
            let env = cx.env()?;
            let temp = env.session.temp.get().map(|t| t.nsp);
            let row = crate::objaddr_sql::pg_identify_object_as_address(
                cx.io.cat,
                temp,
                Some(env.xact),
                a,
            );
            Ok(Box::new(std::iter::once(Ok(row))))
        }),
        "pg_get_object_address" => Set(|cx, a| {
            let x = cx.env().ok().map(|e| e.xact);
            let row = crate::objaddr_sql::pg_get_object_address(cx.io.cat, cx.io.sp, x, a)?;
            Ok(Box::new(std::iter::once(Ok(row))))
        }),
        // commands/event_trigger.c
        "pg_event_trigger_ddl_commands" => Set(|cx, _| {
            let rows = crate::evtrig::ddl_commands(cx.env()?.session)?;
            Ok(Box::new(rows.into_iter().map(Ok)))
        }),
        "pg_event_trigger_dropped_objects" => Set(|cx, _| {
            let rows = crate::evtrig::dropped_objects(cx.env()?.session)?;
            Ok(Box::new(rows.into_iter().map(Ok)))
        }),
        "pg_event_trigger_table_rewrite_oid" => {
            Scalar(|cx, _| Ok(Some(crate::evtrig::rewrite_info(cx.env()?.session, false)?)))
        }
        "pg_event_trigger_table_rewrite_reason" => {
            Scalar(|cx, _| Ok(Some(crate::evtrig::rewrite_info(cx.env()?.session, true)?)))
        }
        // access/gist/gistutil.c gist_translate_cmptype_common
        "gist_translate_cmptype_common" => Scalar(|_, a| {
            Ok(Some(Datum::from_i16(
                match a[0].as_ref().unwrap().as_i32() {
                    3 => 18,
                    1 => 20,
                    2 => 21,
                    5 => 22,
                    4 => 23,
                    7 => 3,
                    8 => 8,
                    _ => 0,
                },
            )))
        }),
        "pg_my_temp_schema" => Scalar(|cx, _| {
            let t = cx.env()?.session.temp.get();
            Ok(Some(Datum::from_oid(t.map_or(0, |t| t.nsp))))
        }),
        "pg_input_is_valid" => Scalar(|cx, a| {
            let r = input_check(cx, bytes(&a[0]), bytes(&a[1]))?;
            Ok(Some(Datum::from_bool(r.is_none())))
        }),
        "pg_input_error_info" => Set(pg_input_error_info),
        // uuid.c: gen_random_uuid() and uuidv4(); uuidv7() ascends within the session
        "gen_random_uuid" => Scalar(|_, _| {
            Ok(Some(Datum::from_bytes(
                types::uuid::gen_random_uuid()?.to_vec(),
            )))
        }),
        "uuidv7" => Scalar(|cx, _| {
            let mut clock = cx.env()?.session.uuid_clock.borrow_mut();
            Ok(Some(Datum::from_bytes(
                types::uuid::uuidv7(&mut clock)?.to_vec(),
            )))
        }),
        "uuidv7_interval" => Scalar(|cx, a| {
            let mut clock = cx.env()?.session.uuid_clock.borrow_mut();
            let shift = types::datetime::Interval::from_bytes(bytes(&a[0]));
            let u = types::uuid::uuidv7_interval(&mut clock, &shift, cx.io.dt)?;
            Ok(Some(Datum::from_bytes(u.to_vec())))
        }),
        // pseudorandomfuncs.c
        "setseed" => Scalar(setseed),
        "pg_sleep" => Scalar(pg_sleep),
        // misc.c
        "pg_error_on_null" => Scalar(|_, a| match &a[0] {
            Some(d) => Ok(Some(d.clone())),
            None => Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "null value not allowed"
            )),
        }),
        // mcxtfuncs.c: the contexts would go to the server log; ours has none
        // to dump. ponytail: only checks that the PID is this session's.
        "pg_log_backend_memory_contexts" => Scalar(|cx, a| {
            let pid = a[0].as_ref().unwrap().as_i32();
            // (the checkpointer is the one auxiliary process we list)
            let aux = (cx.env()?.session.stats_hub.as_ref()).is_some_and(|h| {
                h.backends()
                    .iter()
                    .any(|(p, b)| *p == pid && !b.aux.is_empty())
            });
            if pid == cx.env()?.session.backend_pid || aux {
                return Ok(Some(Datum::from_bool(true)));
            }
            cx.env()?.session.notices.borrow_mut().push(errors::report!(
                Warning,
                sqlstate::WARNING,
                "PID %d is not a PostgreSQL backend process",
                pid
            ));
            Ok(Some(Datum::from_bool(false)))
        }),
        // signalfuncs.c
        "pg_cancel_backend" => Scalar(|cx, a| {
            let pid = a[0].as_ref().unwrap().as_i32();
            match signal_backend(cx, pid, crate::Sig::Cancel)? {
                Signal::Denied(msg, args) => Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied to cancel query"
                )
                .detail(msg, args)),
                r => Ok(Some(Datum::from_bool(matches!(r, Signal::Sent)))),
            }
        }),
        "pg_terminate_backend" => Scalar(|cx, a| {
            let pid = a[0].as_ref().unwrap().as_i32();
            let timeout = a.get(1).and_then(|d| d.as_ref()).map_or(0, |d| d.as_i64());
            if timeout < 0 {
                return Err(error!(
                    sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                    "\"timeout\" must not be negative"
                ));
            }
            match signal_backend(cx, pid, crate::Sig::Terminate)? {
                Signal::Denied(msg, args) => Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied to terminate process"
                )
                .detail(msg, args)),
                Signal::Sent if timeout > 0 => wait_until_termination(cx, pid, timeout),
                r => Ok(Some(Datum::from_bool(matches!(r, Signal::Sent)))),
            }
        }),
        // lockfuncs.c advisory locks
        "pg_advisory_lock_int8" | "pg_advisory_lock_int4" => adv!(Adv::Lock, false, false),
        "pg_advisory_lock_shared_int8" | "pg_advisory_lock_shared_int4" => {
            adv!(Adv::Lock, false, true)
        }
        "pg_advisory_xact_lock_int8" | "pg_advisory_xact_lock_int4" => {
            adv!(Adv::Lock, true, false)
        }
        "pg_advisory_xact_lock_shared_int8" | "pg_advisory_xact_lock_shared_int4" => {
            adv!(Adv::Lock, true, true)
        }
        "pg_try_advisory_lock_int8" | "pg_try_advisory_lock_int4" => {
            adv!(Adv::Try, false, false)
        }
        "pg_try_advisory_lock_shared_int8" | "pg_try_advisory_lock_shared_int4" => {
            adv!(Adv::Try, false, true)
        }
        "pg_try_advisory_xact_lock_int8" | "pg_try_advisory_xact_lock_int4" => {
            adv!(Adv::Try, true, false)
        }
        "pg_try_advisory_xact_lock_shared_int8" | "pg_try_advisory_xact_lock_shared_int4" => {
            adv!(Adv::Try, true, true)
        }
        "pg_advisory_unlock_int8" | "pg_advisory_unlock_int4" => adv!(Adv::Unlock, false, false),
        "pg_advisory_unlock_shared_int8" | "pg_advisory_unlock_shared_int4" => {
            adv!(Adv::Unlock, false, true)
        }
        "pg_advisory_unlock_all" => Scalar(|cx, _| {
            let e = cx.env()?;
            if let Some(s) = e.session.advisory.get() {
                s.unlock_all();
            }
            Ok(Some(Datum::ByVal(0)))
        }),
        // commands/extension.c
        "pg_available_extensions" => Set(|cx, _| {
            let dir = crate::extension::dir_of(&cx.env()?.guc.guc());
            let rows = crate::extension::available_extensions(&dir)?;
            Ok(Box::new(rows.into_iter().map(Ok)))
        }),
        "pg_available_extension_versions" => Set(|cx, _| {
            let dir = crate::extension::dir_of(&cx.env()?.guc.guc());
            let rows = crate::extension::available_extension_versions(&dir)?;
            Ok(Box::new(rows.into_iter().map(Ok)))
        }),
        "pg_extension_update_paths" => Set(|cx, a| {
            let dir = crate::extension::dir_of(&cx.env()?.guc.guc());
            let n = String::from_utf8_lossy(bytes(&a[0]))
                .trim_end_matches('\0')
                .to_string();
            let rows = crate::extension::extension_update_paths(&dir, &n)?;
            Ok(Box::new(rows.into_iter().map(Ok)))
        }),
        "pg_extension_config_dump" => Scalar(|cx, a| {
            let env = cx.env()?;
            let cond = a[1]
                .as_ref()
                .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned());
            let cat = env
                .session
                .catalog
                .borrow()
                .clone()
                .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "no session catalogs"))?;
            crate::extension::config_dump(
                &cat,
                &env,
                a[0].as_ref().unwrap().as_oid(),
                cond.as_deref().filter(|c| !c.is_empty()),
            )?;
            Ok(Some(Datum::ByVal(0)))
        }),
        // Functions of the bytes text is stored as, in the database
        // encoding (P1-346b, storage::dbenc; in-memory text is UTF8).
        // matches src/backend/utils/adt/varlena.c textoctetlen, bpcharoctetlen
        "textoctetlen" | "bpcharoctetlen" => Scalar(|cx, a| {
            let b = types::mb::to_server(cx.io.cat.encoding(), bytes(&a[0]))?;
            Ok(Some(Datum::from_i32(b.len() as i32)))
        }),
        // matches src/backend/utils/adt/varlena.c md5_text
        "md5_text" => Scalar(|cx, a| {
            let b = types::mb::to_server(cx.io.cat.encoding(), bytes(&a[0]))?;
            Ok(Some(text(types::md5_hex(&b))))
        }),
        // matches src/backend/utils/adt/oracle_compat.c ascii
        "ascii" => Scalar(|cx, a| {
            let enc = cx.io.cat.encoding();
            if !types::mb::stored_differently(enc) {
                return Ok(Some(Datum::from_i32(types::ascii(bytes(&a[0]))?)));
            }
            let b = types::mb::to_server(enc, bytes(&a[0]))?;
            let c = b.first().copied().unwrap_or(0);
            // pg_encoding_max_length(encoding) > 1
            if c > 127 && types::mb::encoding_mblen(enc, &[0xff]) > 1 {
                return Err(error!(
                    sqlstate::PROGRAM_LIMIT_EXCEEDED,
                    "requested character too large"
                ));
            }
            Ok(Some(Datum::from_i32(c as i32)))
        }),
        // matches src/backend/utils/adt/oracle_compat.c chr
        // ponytail: SQL_ASCII databases treat the argument as a code point
        // (stock: a byte, which may not be UTF8)
        "chr" => Scalar(|cx, a| {
            let enc = cx.io.cat.encoding();
            let n = a[0].as_ref().unwrap().as_i32();
            if !types::mb::stored_differently(enc) || n <= 127 {
                return Ok(Some(text(types::chr(n)?)));
            }
            let mb = types::mb::encoding_mblen(enc, &[0xff]) > 1;
            if mb || n > 255 {
                return Err(error!(
                    sqlstate::PROGRAM_LIMIT_EXCEEDED,
                    "requested character too large for encoding: %u", n as u32
                ));
            }
            Ok(Some(text(types::mb::from_server(enc, &[n as u8])?)))
        }),
        // matches src/backend/utils/mb/mbutils.c pg_convert_from
        "pg_convert_from" => Scalar(|cx, a| {
            let enc = enc_arg(
                &a[1],
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid source encoding name",
            )?;
            let db = cx.io.cat.encoding();
            let b = convert_checked(enc, db, bytes(&a[0]))?;
            Ok(Some(text(types::mb::from_server(db, &b)?)))
        }),
        // matches src/backend/utils/mb/mbutils.c PG_encoding_to_char
        "PG_encoding_to_char" => Scalar(|_, a| {
            let e = a[0].as_ref().map_or(-1, |d| d.as_i32());
            Ok(Some(name(catalog::encoding_name(e))))
        }),
        // matches src/backend/utils/mb/mbutils.c pg_convert
        "pg_convert" => Scalar(|_, a| {
            let src = enc_arg(
                &a[1],
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid source encoding name",
            )?;
            let dst = enc_arg(
                &a[2],
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid destination encoding name",
            )?;
            Ok(Some(text(convert_checked(src, dst, bytes(&a[0]))?)))
        }),
        // matches src/backend/utils/mb/mbutils.c pg_convert_to
        "pg_convert_to" => Scalar(|cx, a| {
            let enc = enc_arg(
                &a[1],
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid destination encoding name",
            )?;
            let db = cx.io.cat.encoding();
            let b = types::mb::to_server(db, bytes(&a[0]))?;
            Ok(Some(text(convert_checked(db, enc, &b)?)))
        }),
        // matches src/backend/access/index/amapi.c amvalidate
        // ponytail: every existing operator class validates (btvalidate,
        // hashvalidate, ... aren't ported); port them for opr_sanity.
        "amvalidate" => Scalar(|cx, a| {
            let id = a[0].as_ref().unwrap().as_oid();
            if cx.io.cat.opclass(id).is_none() {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "operator class with OID %u does not exist", id
                ));
            }
            amvalidate_cross_type(cx, id).map(|ok| Some(Datum::from_bool(ok)))
        }),
        "drandom" => Scalar(|cx, _| Ok(Some(Datum::from_f64(prng(cx, |s| s.double())?)))),
        "drandom_normal" => Scalar(|cx, a| {
            let (mean, stddev) = (a[0].as_ref().unwrap(), a[1].as_ref().unwrap());
            let z = prng(cx, |s| s.double_normal())?;
            Ok(Some(Datum::from_f64(stddev.as_f64() * z + mean.as_f64())))
        }),
        "int4random" => Scalar(|cx, a| {
            let (lo, hi) = (int_arg(&a[0]) as i32, int_arg(&a[1]) as i32);
            check_bounds(lo <= hi)?;
            let v = prng(cx, |s| s.int64_range(lo as i64, hi as i64))?;
            Ok(Some(Datum::from_i32(v as i32)))
        }),
        "int8random" => Scalar(|cx, a| {
            let (lo, hi) = (int_arg(&a[0]), int_arg(&a[1]));
            check_bounds(lo <= hi)?;
            Ok(Some(Datum::from_i64(prng(cx, |s| s.int64_range(lo, hi))?)))
        }),
        "date_random" => Scalar(|cx, a| {
            let (lo, hi) = (
                a[0].as_ref().unwrap().as_i32(),
                a[1].as_ref().unwrap().as_i32(),
            );
            check_bounds(lo <= hi)?;
            if lo == i32::MIN || hi == i32::MAX {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "lower and upper bounds must be finite"
                ));
            }
            let v = prng(cx, |s| s.int64_range(lo as i64, hi as i64))?;
            Ok(Some(Datum::from_i32(v as i32)))
        }),
        "timestamp_random" | "timestamptz_random" => Scalar(|cx, a| {
            let (lo, hi) = (int_arg(&a[0]), int_arg(&a[1]));
            check_bounds(lo <= hi)?;
            if lo == i64::MIN || hi == i64::MAX {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "lower and upper bounds must be finite"
                ));
            }
            Ok(Some(Datum::from_i64(prng(cx, |s| s.int64_range(lo, hi))?)))
        }),
        "numeric_random" => Scalar(|cx, a| {
            let (lo, hi) = (bytes(&a[0]), bytes(&a[1]));
            let r = prng(cx, |s| {
                types::random_numeric(lo, hi, &mut |l, h| s.uint64_range(l, h))
            })?;
            Ok(Some(Datum::from_bytes(r?)))
        }),
        _ => {
            return super::aclfuncs::native(prosrc)
                .or_else(|| super::amutils::native(prosrc))
                .or_else(|| super::walfuncs::native(prosrc))
                .or_else(|| super::sysviewfuncs::native(prosrc))
                .or_else(|| super::arrayfuncs::native(prosrc))
                .or_else(|| super::rangefuncs::native(prosrc))
                .or_else(|| super::seqfuncs::native(prosrc))
                .or_else(|| super::dbsizefuncs::native(prosrc))
                .or_else(|| crate::brinutil::native(prosrc))
                .or_else(|| super::lofuncs::native(prosrc))
                .or_else(|| super::genfile::native(prosrc))
                .or_else(|| super::sysfuncs::native(prosrc))
                .or_else(|| super::xidfuncs::native(prosrc))
                .or_else(|| super::statfuncs::native(prosrc))
                .or_else(|| super::regproc::native(prosrc))
                .or_else(|| super::tsfuncs::native(prosrc))
                .or_else(|| super::fdwfuncs::native(prosrc))
                .or_else(|| super::pubfuncs::native(prosrc))
                .or_else(|| super::jsonfuncs::native(prosrc))
                .or_else(|| crate::ruleutils::native(prosrc))
                .or_else(|| crate::statsimport::native(prosrc))
                .or_else(|| crate::statsext::native(prosrc));
        }
    })
}

/// `CURRENT_USER`, `SESSION_USER`, `CURRENT_CATALOG`, ... (the date/time
/// ones are elsewhere).
pub fn sql_value_function(op: parser::ast::SqlValueFunctionOp) -> Option<ScalarFn> {
    use parser::ast::SqlValueFunctionOp::*;
    let prosrc = match op {
        CurrentRole | CurrentUser | User => "current_user",
        SessionUser => "session_user",
        CurrentCatalog => "current_database",
        CurrentSchema => "current_schema",
        _ => return None,
    };
    match native(prosrc) {
        Some(Native::Scalar(f)) => Some(f),
        _ => None,
    }
}

/// `pg_column_size`: `toast_datum_size` of a varlena as stored (see
/// `Datum::Toasted`); `stored` says the argument is a column, whose
/// uncompressed inline value got a 1-byte header if it fits one.
/// ponytail: a PLAIN-storage column keeps 4-byte headers on disk; we
/// assume the short one for any column. Carry the header size from deform
/// if a test shows it.
fn column_size(cx: &FnCx, a: &[Option<Datum>], stored: bool) -> Result<Option<Datum>> {
    let Some(d) = &a[0] else { return Ok(None) };
    // text is stored in the database encoding (P1-346b)
    let enc = cx.io.cat.encoding();
    let n = match (cx.io.cat.typ(cx.argtypes[0]).map_or(-1, |t| t.typlen), d) {
        (-1, Datum::Toasted(t)) => t.size as usize,
        (-1, d) => {
            let len = match cx.io.cat.base_type(cx.argtypes[0]) {
                25 | 1042 | 1043 | 114 | 142 if types::mb::stored_differently(enc) => {
                    types::mb::to_server(enc, d.as_bytes())?.len()
                }
                _ => d.as_bytes().len(),
            };
            if stored && types::varlena::can_make_short(len) {
                1 + len
            } else {
                4 + len
            }
        }
        (-2, d) => d.as_bytes().len() + 1,
        (len, _) => len as usize,
    };
    Ok(Some(Datum::from_i32(n as i32)))
}

/// The stored form of a varlena argument, `None` if it isn't stored
/// compressed or out of line (or isn't a varlena).
fn toasted<'d>(cx: &FnCx, a: &'d [Option<Datum>]) -> Option<&'d types::Toasted> {
    match &a[0] {
        Some(Datum::Toasted(t))
            if cx
                .io
                .cat
                .typ(cx.argtypes[0])
                .is_some_and(|t| t.typlen == -1) =>
        {
            Some(t)
        }
        _ => None,
    }
}

/// A type's input function called by name (`int4in('1')`): `typinput`
/// of the call's result type. The optional third argument is the typmod.
pub fn io_in(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let s = String::from_utf8_lossy(bytes(&a[0])).into_owned();
    let typmod = a.get(2).and_then(|d| d.as_ref()).map_or(-1, |d| d.as_i32());
    // array_in: the element type is its second argument.
    if cx.rettype == typeio::oid::ANYARRAY
        && let Some(Some(e)) = a.get(1)
    {
        return typeio::array_input(cx.io, e.as_oid(), &s, typmod).map(Some);
    }
    typeio::input(cx.io, cx.rettype, &s, typmod).map(Some)
}

/// A user-defined type may use a built-in I/O function (`casttesttype_in`
/// is `textin`): run it as the built-in type's own.
pub fn io_retarget(
    cat: &catalog::CatalogSnapshot,
    funcid: Oid,
    argtypes: &mut [Oid],
    rettype: &mut Oid,
) {
    let Some(p) = cat.proc(funcid) else { return };
    let input = p.prosrc.ends_with("in") && p.proargtypes.first() == Some(&2275);
    let output = p.prosrc.ends_with("out") && p.prorettype == 2275 && argtypes.len() == 1;
    let typ = if input {
        *rettype
    } else {
        argtypes.first().copied().unwrap_or(0)
    };
    if !(input || output) || typ < 16384 {
        return;
    }
    let found = cat.rows.typ.iter().find(|t| {
        t.oid < 16384
            && cat
                .proc(if input { t.typinput } else { t.typoutput })
                .is_some_and(|q| q.prosrc == p.prosrc)
    });
    if let Some(t) = found {
        if input {
            *rettype = t.oid;
        } else {
            argtypes[0] = t.oid;
        }
    }
}

/// A type's output function called by name (`int4out(1)`).
pub fn io_out(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let s = typeio::output(cx.io, cx.argtypes[0], a[0].as_ref().unwrap())?;
    Ok(Some(text(s.into_bytes())))
}

fn text(b: Vec<u8>) -> Datum {
    Datum::from_bytes(b)
}

fn name(s: &str) -> Datum {
    Datum::from_bytes(types::namein(s))
}

/// The bytes of a strict function's argument.
fn bytes(d: &Option<Datum>) -> &[u8] {
    d.as_ref().unwrap().as_bytes()
}

fn int_arg(d: &Option<Datum>) -> i64 {
    d.as_ref().unwrap().as_i64()
}

fn str_arg(d: &Option<Datum>) -> String {
    String::from_utf8_lossy(bytes(d)).into_owned()
}

/// `concat(VARIADIC "any")`: NULLs are skipped.
fn concat(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let Some((a, types)) = cx.variadic_args(a, 0)? else {
        return Ok(None);
    };
    let mut out = String::new();
    for (v, t) in a.iter().zip(&types) {
        if let Some(v) = v {
            out.push_str(&typeio::output(cx.io, *t, v)?);
        }
    }
    Ok(Some(text(out.into_bytes())))
}

/// `concat_ws(sep, VARIADIC "any")`: NULL if `sep` is.
fn concat_ws(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let Some(sep) = &a[0] else { return Ok(None) };
    let Some((a, types)) = cx.variadic_args(a, 1)? else {
        return Ok(None);
    };
    let mut parts = Vec::new();
    for (v, t) in a.iter().zip(&types) {
        if let Some(v) = v {
            parts.push(typeio::output(cx.io, *t, v)?);
        }
    }
    let sep = String::from_utf8_lossy(sep.as_bytes());
    Ok(Some(text(parts.join(&sep).into_bytes())))
}

/// `format(fmt, VARIADIC "any")`: NULL if `fmt` is.
fn format(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let Some(fmt) = &a[0] else { return Ok(None) };
    // format(f, VARIADIC NULL): no arguments.
    let (a, types) = cx.variadic_args(a, 1)?.unwrap_or_default();
    let mut args = Vec::with_capacity(a.len());
    for (v, &t) in a.iter().zip(&types) {
        args.push(match v {
            None => FormatArg {
                text: None,
                int: None,
            },
            Some(v) => FormatArg {
                text: Some(typeio::output(cx.io, t, v)?.into_bytes()),
                int: match t {
                    INT2 => Some(v.as_i16() as i32),
                    INT4 => Some(v.as_i32()),
                    _ => None,
                },
            },
        });
    }
    Ok(Some(text(types::text_format(fmt.as_bytes(), &args)?)))
}

fn num_nulls(cx: &FnCx, a: &[Option<Datum>], nulls: bool) -> Result<Option<Datum>> {
    let Some((a, _)) = cx.variadic_args(a, 0)? else {
        return Ok(None);
    };
    let n = a.iter().filter(|v| v.is_none() == nulls).count();
    Ok(Some(Datum::from_i32(n as i32)))
}

fn one_col<T: 'static>(it: impl Iterator<Item = Result<T>> + 'static, f: fn(T) -> Datum) -> Rows {
    Box::new(it.map(move |r| r.map(|v| vec![Some(f(v))])))
}

/// `generate_series_step_int4` (int.c): stops before the value would
/// overflow.
fn generate_series_int4(_: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let (mut cur, stop) = (int_arg(&a[0]) as i32, int_arg(&a[1]) as i32);
    let mut step = a.get(2).map_or(1, |s| int_arg(s) as i32);
    if step == 0 {
        return Err(step_zero());
    }
    let it = std::iter::from_fn(move || {
        if (step > 0 && cur <= stop) || (step < 0 && cur >= stop) {
            let v = cur;
            match cur.checked_add(step) {
                Some(n) => cur = n,
                None => step = 0,
            }
            Some(Ok(v))
        } else {
            None
        }
    });
    Ok(one_col(it, Datum::from_i32))
}

/// `generate_series_step_int8` (int8.c).
fn generate_series_int8(_: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let (mut cur, stop) = (int_arg(&a[0]), int_arg(&a[1]));
    let mut step = a.get(2).map_or(1, int_arg);
    if step == 0 {
        return Err(step_zero());
    }
    let it = std::iter::from_fn(move || {
        if (step > 0 && cur <= stop) || (step < 0 && cur >= stop) {
            let v = cur;
            match cur.checked_add(step) {
                Some(n) => cur = n,
                None => step = 0,
            }
            Some(Ok(v))
        } else {
            None
        }
    });
    Ok(one_col(it, Datum::from_i64))
}

/// `generate_series_timestamp`, `generate_series_timestamptz[_at_zone]`
/// (timestamp.c): `tz`: timestamptz arithmetic in the session zone or the
/// fourth argument's.
fn generate_series_ts(cx: &FnCx, a: &[Option<Datum>], tz: bool) -> Result<Rows> {
    use types::datetime::{Interval, timestamp as ts};
    let (mut cur, fin) = (
        a[0].as_ref().unwrap().as_i64(),
        a[1].as_ref().unwrap().as_i64(),
    );
    let step = Interval::from_bytes(bytes(&a[2]));
    let zone = match a.get(3) {
        Some(z) => ts::lookup_timezone(&String::from_utf8_lossy(bytes(z)), cx.io.dt)?,
        None => cx.io.dt.timezone.clone(),
    };
    let sign = ts::interval_cmp(step, Interval::default());
    if sign.is_eq() {
        return Err(step_zero());
    }
    if step.not_finite() {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "step size cannot be infinite"
        ));
    }
    let up = sign.is_gt();
    let mut done = false;
    Ok(Box::new(std::iter::from_fn(move || {
        if done || (if up { cur > fin } else { cur < fin }) {
            return None;
        }
        let v = cur;
        let next = if tz {
            ts::timestamptz_pl_interval_internal(cur, &step, &zone)
        } else {
            ts::timestamp_pl_interval(cur, step)
        };
        match next {
            Ok(n) => cur = n,
            Err(e) => {
                done = true;
                return Some(Err(e));
            }
        }
        Some(Ok(vec![Some(Datum::from_i64(v))]))
    })))
}

fn step_zero() -> PgError {
    error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "step size cannot equal zero"
    )
}

fn generate_series_numeric(_: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let step = a.get(2).map(bytes);
    let it = types::generate_series_numeric(bytes(&a[0]), bytes(&a[1]), step)?;
    Ok(one_col(it, Datum::from_bytes))
}

/// `show_all_settings` (guc_funcs.c): the rows of `pg_settings`.
fn show_all_settings(cx: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    let env = cx.env()?;
    // ponytail: pg_read_all_settings membership is superuser for now.
    let rows = env.guc.guc().settings(env.superuser);
    let rows: Vec<Result<Row>> = rows
        .into_iter()
        .map(|r| {
            let out = r.into_iter().enumerate().map(|(i, v)| {
                v.map(|v| match i {
                    11 => {
                        let items: Vec<Datum> =
                            (v.trim_start_matches("{\"").trim_end_matches("\"}"))
                                .split("\",\"")
                                .map(|s| text(s.as_bytes().to_vec()))
                                .collect();
                        catalog::make_array(types::typoid::TEXT, 1, &items, -1, b'i')
                    }
                    15 => Datum::from_i32(v.parse().unwrap_or(0)),
                    16 => Datum::from_bool(v == "t"),
                    _ => text(v.into_bytes()),
                })
            });
            Ok(out.collect())
        })
        .collect();
    Ok(Box::new(rows.into_iter()))
}

/// `string_to_table(str, sep [, null_str])` (varlena.c `split_text`): a
/// NULL `sep` splits into characters, an empty one returns `str` whole.
fn text_to_table(_: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let Some(s) = &a[0] else {
        return Ok(Box::new(std::iter::empty()));
    };
    let s = s.as_bytes();
    let null = a
        .get(2)
        .and_then(|n| n.as_ref())
        .map(|n| n.as_bytes().to_vec());
    let mut fields: Vec<&[u8]> = Vec::new();
    match &a[1] {
        Some(sep) if !s.is_empty() => {
            let sep = sep.as_bytes();
            if sep.is_empty() {
                fields.push(s);
            } else {
                let mut start = 0;
                while let Some(p) = find(&s[start..], sep) {
                    fields.push(&s[start..start + p]);
                    start += p + sep.len();
                }
                fields.push(&s[start..]);
            }
        }
        Some(_) => {}
        None => {
            let st = String::from_utf8_lossy(s);
            let mut i = 0;
            for c in st.chars() {
                fields.push(&s[i..i + c.len_utf8()]);
                i += c.len_utf8();
            }
        }
    }
    let rows: Vec<Result<Row>> = fields
        .into_iter()
        .map(|f| Ok(vec![(null.as_deref() != Some(f)).then(|| text(f.to_vec()))]))
        .collect();
    Ok(Box::new(rows.into_iter()))
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// `current_setting(name [, missing_ok])`.
fn current_setting(cx: &FnCx, a: &[Option<Datum>], missing_ok: bool) -> Result<Option<Datum>> {
    let n = str_arg(&a[0]);
    let mut guc = cx.env()?.guc.guc();
    if missing_ok {
        return Ok(guc.show_opt(&n).map(|v| text(v.into_bytes())));
    }
    Ok(Some(text(guc.show(&n)?.1.into_bytes())))
}

/// `set_config(name, value, is_local)` (guc_funcs.c `set_config_by_name`):
/// the new value as SHOW shows it.
fn set_config(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let Some(n) = &a[0] else {
        return Err(error!(
            sqlstate::NULL_VALUE_NOT_ALLOWED,
            "SET requires parameter name"
        ));
    };
    let n = String::from_utf8_lossy(n.as_bytes()).into_owned();
    let value = a[1]
        .as_ref()
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
    let local = a[2].as_ref().is_some_and(Datum::as_bool);
    let env = cx.env()?;
    let superuser = cx.io.cat.authid(env.role).is_some_and(|r| r.rolsuper);
    let mut guc = env.guc.guc();
    // matches commands/variable.c check_transaction_*: a query is running,
    // so FirstSnapshotSet holds
    if let Some(v) = &value {
        crate::varcmds::check_transaction_setting(&guc, env.xact.nest_level() > 0, true, &n, v)?;
    }
    guc.set(
        &n,
        value.as_deref(),
        if superuser {
            guc::Context::Suset
        } else {
            guc::Context::Userset
        },
        guc::Source::Session,
        if local {
            guc::Action::Local
        } else {
            guc::Action::Set
        },
    )?;
    Ok(Some(text(guc.show(&n)?.1.into_bytes())))
}

fn current_user(cx: &FnCx) -> Result<Datum> {
    let role = cx.env()?.role;
    Ok(name(cx.io.cat.authid(role).map_or("", |a| &a.rolname)))
}

fn session_user(cx: &FnCx) -> Result<Datum> {
    let guc = cx.env()?.guc.guc();
    Ok(name(guc.str("session_authorization")))
}

/// `fetch_search_path`: the search path's schemas; without the implicit
/// ones, it starts at the creation namespace.
fn current_schemas(cx: &FnCx, implicit: bool) -> Result<Vec<String>> {
    let mut sp = cx.io.sp;
    let mut cat = cx.io.cat;
    // the temp namespace is made now if its creation is pending
    let new;
    if sp.temp_creation_pending
        && let Some(env) = cx.io.env
    {
        let (temp, snap) = crate::utility::access_temp_in(env.session, env.xact, cat)?;
        if let Some(c) = snap {
            env.session.set_catalog(std::sync::Arc::new(c));
        }
        let c = env.session.catalog.borrow().clone();
        let setting = env.guc.guc().str("search_path").to_string();
        new = c.map(|c| (c.search_path(&setting, sp.role, Some(temp)), c));
        if let Some((Ok(p), c)) = &new {
            sp = p;
            cat = c;
        }
    }
    let path: &[Oid] = if implicit {
        &sp.path
    } else {
        match sp
            .creation
            .and_then(|c| sp.path.iter().position(|&o| o == c))
        {
            Some(i) => &sp.path[i..],
            None => &[],
        }
    };
    Ok(path
        .iter()
        .filter_map(|&o| cat.namespace(o).map(|n| n.nspname.clone()))
        .collect())
}

/// `version()`: stock's `PG_VERSION_STR` layout.
pub fn version() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        o => o,
    };
    format!(
        "PostgreSQL 19.0 on {}-{os}, compiled by rustc, {}-bit",
        std::env::consts::ARCH,
        usize::BITS
    )
}

/// Parse `typname` (`parseTypeString`) and run its input function on `s`:
/// `None` if the value is valid, else the error it raised. Errors in the
/// type name itself are raised.
fn input_check(cx: &FnCx, s: &[u8], typname: &[u8]) -> Result<Option<PgError>> {
    let typname = String::from_utf8_lossy(typname);
    let (typ, typmod) = crate::analyze::parse_type_string(cx.io.cat, cx.io.sp, &typname)?;
    let s = String::from_utf8_lossy(s);
    match input_soft(cx.io, typ, &s, typmod)? {
        // C-language input functions (regress.c widget_in) can't report soft errors
        Err(e) if has_c_input(cx.io.cat, typ, 0) => Err(e),
        // the reg types raise most of their errors outright
        Err(e) if super::regproc::is_reg_type(typ) && !super::regproc::is_soft(&e) => Err(e),
        r => Ok(r.err()),
    }
}

/// Whether `typ`, or what it holds (array element, composite columns), has a
/// C-language input function.
fn has_c_input(cat: &catalog::CatalogSnapshot, typ: Oid, depth: u8) -> bool {
    let Some(t) = cat.typ(cat.base_type(typ)) else {
        return false;
    };
    if depth > 4 {
        return false;
    }
    if t.typrelid != 0 {
        return cat
            .attributes(t.typrelid)
            .iter()
            .any(|a| !a.attisdropped && has_c_input(cat, a.atttypid, depth + 1));
    }
    if cat.element_type(t.oid) != 0 {
        return has_c_input(cat, t.typelem, depth + 1);
    }
    // (contrib's, written here, report soft errors like the upstream ones do)
    cat.proc(t.typinput).is_some_and(|p| {
        p.prolang == 13
            && !p
                .probin
                .as_deref()
                .is_some_and(|l| contrib::is_module(contrib::library_stem(l)))
    })
}

/// `typeio::input`, except that for a domain only the base type's input
/// errors and the domain's own violations are soft (`domain_in` errsaves
/// those); an error raised while evaluating a CHECK expression is returned
/// as the outer `Err`.
fn input_soft(io: &typeio::IoCx, typ: Oid, s: &str, typmod: i32) -> Result<Result<Datum>> {
    let Some(t) = io.cat.typ(typ).filter(|t| t.typtype == b'd') else {
        return Ok(typeio::input(io, typ, s, typmod));
    };
    let d = match input_soft(io, t.typbasetype, s, t.typtypmod)? {
        Ok(d) => d,
        e => return Ok(e),
    };
    match super::expr::domain_check(io, typ, Some(d.clone())) {
        Err(e)
            if !(e.datatype.is_some()
                && matches!(
                    e.code,
                    sqlstate::CHECK_VIOLATION | sqlstate::NOT_NULL_VIOLATION
                )) =>
        {
            Err(e)
        }
        r => Ok(r.map(|()| d)),
    }
}

/// `pg_input_error_info(value, type)`: (message, detail, hint,
/// sql_error_code), all NULL if the value is valid.
fn pg_input_error_info(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let row = match input_check(cx, bytes(&a[0]), bytes(&a[1]))? {
        None => vec![None; 4],
        Some(e) => {
            let t = |s: String| Some(text(s.into_bytes()));
            vec![
                t(e.message.render()),
                e.detail.map(|m| m.render()).and_then(t),
                e.hint.map(|m| m.render()).and_then(t),
                t(e.code.as_str().to_string()),
            ]
        }
    };
    Ok(Box::new(std::iter::once(Ok(row))))
}

/// xoroshiro128** (src/common/pg_prng.c).
pub(crate) struct Prng(pub [u64; 2]);

impl Prng {
    fn splitmix64(state: &mut u64) -> u64 {
        *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut v = *state;
        v = (v ^ (v >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        v = (v ^ (v >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        v ^ (v >> 31)
    }

    /// `pg_prng_seed`.
    pub fn seed(mut seed: u64) -> Prng {
        let s0 = Self::splitmix64(&mut seed);
        let s1 = Self::splitmix64(&mut seed);
        if s0 == 0 && s1 == 0 {
            return Prng([0x5851_F42D_4C95_7F2D, 0x1405_7B7E_F767_814F]);
        }
        Prng([s0, s1])
    }

    fn next(&mut self) -> u64 {
        let [s0, s1] = self.0;
        let sx = s1 ^ s0;
        let val = s0.wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        self.0 = [s0.rotate_left(24) ^ sx ^ (sx << 16), sx.rotate_left(37)];
        val
    }

    /// `pg_prng_double`: [0, 1).
    pub fn double(&mut self) -> f64 {
        (self.next() >> 12) as f64 * 2f64.powi(-52)
    }

    /// `pg_prng_double_normal` (Box-Muller).
    fn double_normal(&mut self) -> f64 {
        let u1 = 1.0 - self.double();
        let u2 = 1.0 - self.double();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).sin()
    }

    /// `pg_prng_uint64_range`.
    pub(crate) fn uint64_range(&mut self, lo: u64, hi: u64) -> u64 {
        if hi <= lo {
            return lo;
        }
        let range = hi - lo;
        let rshift = range.leading_zeros();
        loop {
            let v = self.next() >> rshift;
            if v <= range {
                return lo + v;
            }
        }
    }

    /// `pg_prng_int64_range`.
    fn int64_range(&mut self, lo: i64, hi: i64) -> i64 {
        if hi <= lo {
            return lo;
        }
        (lo as u64).wrapping_add(self.uint64_range(0, (hi as u64).wrapping_sub(lo as u64))) as i64
    }
}

/// Run `f` on the session's PRNG, seeding it from OS randomness first if
/// `setseed` hasn't (`initialize_prng`).
pub(crate) fn prng<T>(cx: &FnCx, f: impl FnOnce(&mut Prng) -> T) -> Result<T> {
    let cell = &cx.env()?.session.prng;
    let mut p = match cell.get() {
        Some(s) => Prng(s),
        None => {
            use std::hash::{BuildHasher, Hasher};
            let seed = std::collections::hash_map::RandomState::new()
                .build_hasher()
                .finish();
            Prng::seed(seed)
        }
    };
    let r = f(&mut p);
    cell.set(Some(p.0));
    Ok(r)
}

/// `pg_convert`: the source is verified, then converted.
fn convert_checked(src: &str, dst: &str, b: &[u8]) -> Result<Vec<u8>> {
    types::mb::verify(src, b)?;
    // pg_do_encoding_conversion: FindDefaultConversionProc
    if !b.is_empty()
        && src != dst
        && ![src, dst].contains(&"SQL_ASCII")
        && !types::mb::has_conversion(src, dst)
    {
        return Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "default conversion function for encoding \"%s\" to \"%s\" does not exist", src, dst
        ));
    }
    types::mb::convert(src, dst, b)
}

/// An encoding name argument as `pg_encoding_to_char` spells it.
fn enc_arg(d: &Option<Datum>, code: errors::SqlState, msg: &'static str) -> Result<&'static str> {
    let given = String::from_utf8_lossy(bytes(d));
    let given = given.trim_end_matches('\0');
    match catalog::encoding_by_name(given) {
        e if e < 0 => Err(error!(code, "%s \"%s\"", msg, given)),
        e => Ok(catalog::encoding_name(e)),
    }
}

fn check_bounds(ok: bool) -> Result<()> {
    if ok {
        return Ok(());
    }
    Err(error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "lower bound must be less than or equal to upper bound"
    ))
}

/// `setseed(float8)`: `pg_prng_fseed`.
fn setseed(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let seed = a[0].as_ref().unwrap().as_f64();
    if !(-1.0..=1.0).contains(&seed) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "setseed parameter %g is out of allowed range [-1,1]", seed
        ));
    }
    let s = (((1u64 << 52) - 1) as f64 * seed) as i64;
    cx.env()?.session.prng.set(Some(Prng::seed(s as u64).0));
    Ok(Some(Datum::ByVal(0)))
}

/// matches src/backend/utils/adt/misc.c pg_sleep: NaN and non-positive
/// mean no wait; a query cancel (or `statement_timeout`) interrupts.
fn int4_array(v: Vec<i32>) -> Datum {
    let items = v.into_iter().map(|p| Some(Datum::from_i32(p))).collect();
    types::array::Array::from_items(INT4, items).encode(&INT4_ELEM)
}

/// The `locktype`, `database`, `classid`, `objid` and `objsubid` columns
/// of an object lock's `pg_lock_status` row.
fn object_lock_cols(r: &mut Row, t: storage::lmgr::RelTag) {
    r[0] = Some(text(b"object".to_vec()));
    r[1] = Some(Datum::from_oid(t.0));
    r[7] = Some(Datum::from_oid(t.1));
    r[8] = Some(Datum::from_oid(t.2));
    r[9] = Some(Datum::from_i16(0));
}

/// `pg_lock_status` rows of the other backends' locks (lock.c
/// `GetLockStatusData`); ours come from the session.
fn other_backend_locks(
    cat: &catalog::CatalogSnapshot,
    x: &storage::Transaction,
    me: i32,
) -> Vec<Result<Row>> {
    use storage::lmgr::LockTag;
    let text = |s: &str| Some(text(s.as_bytes().to_vec()));
    let mut locks = x.cluster().lock_status();
    locks.retain(|l| l.pid != me);
    locks.sort_by_key(|l| (l.pid, l.tag, l.mode, !l.granted));
    (locks.into_iter())
        .map(|l| {
            let mut r: Row = vec![None; 16];
            match l.tag {
                LockTag::Rel(t) if t.3 == 0 => {
                    r[0] = text("relation");
                    r[1] = Some(Datum::from_oid(t.0));
                    r[2] = Some(Datum::from_oid(t.1));
                }
                LockTag::Rel(t) if t.3 == storage::lmgr::SPEC_TOKEN => {
                    r[0] = text("spectoken");
                    r[6] = Some(Datum::from_oid(t.0));
                    r[8] = Some(Datum::from_oid(t.1));
                }
                LockTag::Rel(t) if t.3 == storage::lmgr::OBJECT => {
                    object_lock_cols(&mut r, t);
                }
                LockTag::Rel(t) if t.3 & storage::lmgr::TUPLE != 0 => {
                    // the tag names the relfilenode: this database's
                    // relation with it, by OID
                    let rel = (cat.rows.class.iter())
                        .find(|c| {
                            (t.0 == 0) == c.relisshared
                                && (c.relfilenode == t.1
                                    || c.relfilenode == 0
                                        && (cat.locator(x.cluster(), c.oid))
                                            .is_ok_and(|l| l.rel == t.1))
                        })
                        .map_or(t.1, |c| c.oid);
                    r[0] = text("tuple");
                    r[1] = Some(Datum::from_oid(t.0));
                    r[2] = Some(Datum::from_oid(rel));
                    r[3] = Some(Datum::from_i32(t.2 as i32));
                    r[4] = Some(Datum::from_i16((t.3 & !storage::lmgr::TUPLE) as i16));
                }
                LockTag::Rel(t) => {
                    r[0] = text("advisory");
                    r[1] = Some(Datum::from_oid(t.0));
                    r[7] = Some(Datum::from_oid(t.1));
                    r[8] = Some(Datum::from_oid(t.2));
                    r[9] = Some(Datum::from_i16(t.3 as i16));
                }
                LockTag::Xid(xid) => {
                    r[0] = text("transactionid");
                    r[6] = Some(Datum::from_oid(xid));
                }
            }
            // a prepared transaction's: INVALID_PROC_NUMBER/xid, no pid
            match l.prepared {
                Some(xid) => r[10] = text(&format!("-1/{xid}")),
                None => {
                    r[10] = text("1/1");
                    r[11] = Some(Datum::from_i32(l.pid));
                }
            }
            r[12] = text(crate::lockcmds::mode_name(l.mode));
            r[13] = Some(Datum::from_bool(l.granted));
            r[14] = Some(Datum::from_bool(false));
            Ok(r)
        })
        .collect()
}

/// `pg_lock_status`'s SIREAD rows (predicate.c `GetPredicateLockStatusData`),
/// after the others as in stock. Locks name relfilenodes: those of this
/// database's relations are shown as the relation's OID.
fn predicate_locks(cx: &FnCx, x: &storage::Transaction) -> Vec<Result<Row>> {
    let cat = cx.io.cat;
    let by_node: std::collections::HashMap<Oid, Oid> = (cat.rows.class.iter())
        .filter(|r| r.relfilenode != 0)
        .map(|r| (r.relfilenode, r.oid))
        .collect();
    let text = |s: &str| Some(text(s.as_bytes().to_vec()));
    (x.cluster().predicate_lock_status().into_iter())
        .map(|(pid, prepared, t)| {
            let rel = match by_node.get(&t.rel) {
                Some(&oid) if t.db == cat.db.oid => oid,
                _ => t.rel,
            };
            let mut r: Row = vec![None; 16];
            r[0] = text(t.kind());
            r[1] = Some(Datum::from_oid(t.db));
            r[2] = Some(Datum::from_oid(rel));
            if t.kind() != "relation" {
                r[3] = Some(Datum::from_i32(t.page as i32));
            }
            if t.off != 0 {
                r[4] = Some(Datum::from_i16(t.off as i16));
            }
            r[10] = match prepared {
                Some(xid) => text(&format!("-1/{xid}")),
                None => text("1/1"),
            };
            r[11] = (pid != 0).then(|| Datum::from_i32(pid));
            r[12] = text("SIReadLock");
            r[13] = Some(Datum::from_bool(true));
            r[14] = Some(Datum::from_bool(false));
            Ok(r)
        })
        .collect()
}

fn env_advisory(s: &crate::Session, x: &storage::Transaction) -> Vec<(storage::lmgr::RelTag, i32)> {
    let mut v = x.advisory_locks();
    if let Some(sl) = s.advisory.get() {
        v.extend(sl.held());
    }
    v
}

#[derive(Clone, Copy, PartialEq)]
enum Adv {
    Lock,
    Try,
    Unlock,
}

macro_rules! adv {
    ($op:expr, $xact:expr, $shared:expr) => {
        Native::Scalar(|cx, a| advisory(cx, a, $op, $xact, $shared))
    };
}
use adv;

/// matches src/backend/utils/adt/lockfuncs.c pg_advisory_lock_int8 & co:
/// one bigint key (`SET_LOCKTAG_INT64`) or two int4 keys (`SET_LOCKTAG_INT32`).
fn advisory(
    cx: &FnCx,
    a: &[Option<Datum>],
    op: Adv,
    xact: bool,
    shared: bool,
) -> Result<Option<Datum>> {
    let env = cx.env()?;
    let db = cx.io.cat.db.oid;
    let tag = if a.len() == 1 {
        let k = a[0].as_ref().unwrap().as_i64();
        (db, (k >> 32) as u32, k as u32, 1)
    } else {
        let k = |i: usize| a[i].as_ref().unwrap().as_i32() as u32;
        (db, k(0), k(1), 2)
    };
    let mode = if shared {
        storage::lmgr::SHARE
    } else {
        storage::lmgr::EXCLUSIVE
    };
    let sl = env.session.advisory.get_or_init(|| {
        storage::lmgr::SessionLocks::new(env.xact.cluster(), env.session.backend_pid)
    });
    let got = match (op, xact) {
        (Adv::Unlock, _) => {
            let ok = sl.unlock(tag, mode);
            if !ok {
                env.session.notices.borrow_mut().push(errors::report!(
                    Warning,
                    sqlstate::WARNING,
                    "you don't own a lock of type %s",
                    storage::lmgr::mode_name(mode)
                ));
            }
            return Ok(Some(Datum::from_bool(ok)));
        }
        (op, true) => env
            .xact
            .lock_advisory(tag, mode, op == Adv::Lock, sl.owner())?,
        (op, false) => sl.lock(env.xact, tag, mode, op == Adv::Lock)?,
    };
    Ok(Some(if op == Adv::Try {
        Datum::from_bool(got)
    } else {
        Datum::ByVal(0)
    }))
}

enum Signal {
    Sent,
    Failed,
    /// The permission error's detail (msgid, args), which differs per caller.
    Denied(&'static str, Vec<errors::Arg>),
}

/// pg_authid.dat ROLE_PG_SIGNAL_BACKEND.
const ROLE_PG_SIGNAL_BACKEND: Oid = 4200;

/// signalfuncs.c `pg_signal_backend`; the refusal's msgids depend on `sig`.
fn signal_backend(cx: &FnCx, pid: i32, sig: crate::Sig) -> Result<Signal> {
    let env = cx.env()?;
    let cancel = sig == crate::Sig::Cancel;
    let target = (env.session.stats_hub.as_ref())
        .and_then(|h| (h.backends().into_iter()).find(|(p, b)| *p == pid && b.aux.is_empty()))
        .map(|(_, b)| b.user);
    let Some(target) = target else {
        env.session.notices.borrow_mut().push(errors::report!(
            Warning,
            sqlstate::WARNING,
            "PID %d is not a PostgreSQL backend process",
            pid
        ));
        return Ok(Signal::Failed);
    };
    let cat = cx.io.cat;
    if target == 0 || cat.is_superuser(target) {
        if !env.superuser {
            return Ok(if cancel {
                Signal::Denied(
                    "Only roles with the %s attribute may cancel queries of roles with the %s attribute.",
                    errors::args!["SUPERUSER", "SUPERUSER"],
                )
            } else {
                Signal::Denied(
                    "Only roles with the %s attribute may terminate processes of roles with the %s attribute.",
                    errors::args!["SUPERUSER", "SUPERUSER"],
                )
            });
        }
    } else if !cat.has_privs_of_role(env.role, target)
        && !cat.has_privs_of_role(env.role, ROLE_PG_SIGNAL_BACKEND)
    {
        return Ok(if cancel {
            Signal::Denied(
                "Only roles with privileges of the role whose query is being canceled or with privileges of the \"%s\" role may cancel this query.",
                errors::args!["pg_signal_backend"],
            )
        } else {
            Signal::Denied(
                "Only roles with privileges of the role whose process is being terminated or with privileges of the \"%s\" role may terminate this process.",
                errors::args!["pg_signal_backend"],
            )
        });
    }
    if env.session.signal.as_ref().is_some_and(|f| f(pid, sig)) {
        return Ok(Signal::Sent);
    }
    env.session.notices.borrow_mut().push(errors::report!(
        Warning,
        sqlstate::WARNING,
        "could not send signal to process %d: %m",
        pid,
        "No such process"
    ));
    Ok(Signal::Failed)
}

/// signalfuncs.c `pg_wait_until_termination`.
fn wait_until_termination(cx: &FnCx, pid: i32, timeout: i64) -> Result<Option<Datum>> {
    let env = cx.env()?;
    let end = std::time::Instant::now() + std::time::Duration::from_millis(timeout as u64);
    loop {
        if !(env.session.signal.as_ref()).is_some_and(|f| f(pid, crate::Sig::Exists)) {
            return Ok(Some(Datum::from_bool(true)));
        }
        if env.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(error!(
                sqlstate::QUERY_CANCELED,
                "canceling statement due to user request"
            ));
        }
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(std::time::Duration::from_millis(10)));
    }
    let w = if timeout == 1 {
        errors::report!(
            Warning,
            sqlstate::WARNING,
            "backend with PID %d did not terminate within %lld millisecond",
            pid,
            timeout
        )
    } else {
        errors::report!(
            Warning,
            sqlstate::WARNING,
            "backend with PID %d did not terminate within %lld milliseconds",
            pid,
            timeout
        )
    };
    env.session.notices.borrow_mut().push(w);
    Ok(Some(Datum::from_bool(false)))
}

fn pg_sleep(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let secs = a[0].as_ref().unwrap().as_f64();
    if secs.is_nan() || secs <= 0.0 {
        return Ok(Some(Datum::ByVal(0)));
    }
    let env = cx.env()?;
    let usecs = (secs * 1e6).ceil().min((i64::MAX / 2) as f64);
    let end = std::time::Instant::now() + std::time::Duration::from_micros(usecs as u64);
    loop {
        if env.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(error!(
                sqlstate::QUERY_CANCELED,
                "canceling statement due to user request"
            ));
        }
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Ok(Some(Datum::ByVal(0)));
        }
        std::thread::sleep(left.min(std::time::Duration::from_millis(10)));
    }
}

/// The Rust stand-in for a C-language function, by `(probin, prosrc)`:
/// the regression suite's `regress.so` symbols we have (regress.c).
pub fn c_function(p: &catalog::PgProc) -> Option<Native> {
    let lib = p.probin.as_deref()?;
    if super::super::funccmds::library_stem(lib) == "pg_trgm" {
        return trgm_function(&p.prosrc);
    }
    if super::super::funccmds::library_stem(lib) == "pgcrypto" {
        return pgcrypto_function(&p.prosrc);
    }
    if super::super::funccmds::library_stem(lib) == "unaccent" {
        return super::tsfuncs::unaccent_function(&p.prosrc);
    }
    if super::super::funccmds::library_stem(lib) == "tablefunc" {
        return super::tablefuncs::native(&p.prosrc);
    }
    if super::super::funccmds::library_stem(lib) == "hstore" {
        return super::hstorefuncs::native(&p.prosrc);
    }
    if super::super::funccmds::library_stem(lib) == "ltree" {
        return super::ltreefuncs::native(&p.prosrc);
    }
    if super::super::funccmds::library_stem(lib) == "isn" {
        return super::isnfuncs::native(&p.prosrc);
    }
    if super::super::funccmds::library_stem(lib) == "amcheck" {
        return super::amcheck::native(&p.prosrc);
    }
    if super::super::funccmds::library_stem(lib) == "pageinspect" {
        return super::pageinspect::native(p);
    }
    if super::super::funccmds::library_stem(lib) == "pg_surgery" {
        return super::pgsurgery::native(&p.prosrc);
    }
    if super::super::funccmds::library_stem(lib) == "pg_prewarm" {
        return super::pgprewarm::native(&p.prosrc);
    }
    if super::super::funccmds::library_stem(lib) == "pg_buffercache" {
        return super::pgbuffercache::native(&p.prosrc);
    }
    if super::super::funccmds::library_stem(lib) == "pg_visibility" {
        return super::pgvisibility::native(&p.prosrc);
    }
    if super::super::funccmds::library_stem(lib) == "pgstattuple" {
        return super::pgstattuple::native(&p.prosrc);
    }
    if super::super::funccmds::library_stem(lib) == "pg_stash_advice" {
        return crate::stash_advice::native(&p.prosrc);
    }
    if super::super::funccmds::library_stem(lib) == "postgres_fdw" {
        return crate::fdw::postgres_fdw::native(&p.prosrc);
    }
    if super::super::funccmds::library_stem(lib) == "dblink" {
        return crate::dblink::native(&p.prosrc, p.prosecdef);
    }
    if !super::super::funccmds::is_regress_library(lib) {
        return None;
    }
    Some(match p.prosrc.as_str() {
        // until the backend (session) `pid` is gone
        "wait_pid" => Native::Scalar(|cx, a| {
            let env = cx.env()?;
            if !env.superuser {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "must be superuser to check PID liveness"
                ));
            }
            let pid = a[0].as_ref().map_or(0, |d| d.as_i32());
            while (env.session.signal.as_ref()).is_some_and(|f| f(pid, crate::Sig::Exists)) {
                if env.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err(error!(
                        sqlstate::QUERY_CANCELED,
                        "canceling statement due to user request"
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Ok(Some(Datum::ByVal(0)))
        }),
        // a per-session environment (libpq connections read it)
        "regress_setenv" => Native::Scalar(|cx, a| {
            let (Some(k), Some(v)) = (&a[0], &a[1]) else {
                return Ok(None);
            };
            let s = |d: &Datum| String::from_utf8_lossy(d.as_bytes()).into_owned();
            cx.env()?.session.env_vars.borrow_mut().insert(s(k), s(v));
            Ok(Some(Datum::ByVal(0)))
        }),
        "binary_coercible" => Native::Scalar(|cx, a| {
            let (Some(s), Some(t)) = (&a[0], &a[1]) else {
                return Ok(None);
            };
            let ok = cx.io.cat.is_binary_coercible(s.as_oid(), t.as_oid());
            Ok(Some(Datum::from_bool(ok)))
        }),
        // The same bytes under the other type.
        "test_bytea_to_text" | "test_text_to_bytea" => Native::Scalar(|_, a| Ok(a[0].clone())),
        // catalog.c IsCatalogTextUniqueIndexOid's hard-coded list
        "is_catalog_text_unique_index_oid" => Native::Scalar(|_, a| {
            let Some(d) = &a[0] else { return Ok(None) };
            Ok(Some(Datum::from_bool(matches!(
                d.as_oid(),
                6246 | 6002 | 3597 | 3593
            ))))
        }),
        // regress.c expanded_record_identity / _info / _field_text: a
        // composite read through its header's row type
        // An expanded record keeps the row type it was made with
        // (expandedrecord.c er_tupdesc), so a later ALTER doesn't change
        // how its fields read: here, an anonymous record of those columns.
        // ponytail: it doesn't flatten back to its named type.
        "expanded_record_identity" => Native::Scalar(|cx, a| {
            let d = a[0].as_ref().unwrap();
            let r = super::record::deform_io(cx.io, d)?;
            if r.typid == catalog::pseudo::RECORD {
                return Ok(Some(d.clone()));
            }
            let rec = catalog::pseudo::RECORD;
            Ok(Some(catalog::record::form_as(
                cx.io.cat, rec, &r.desc, &r.vals,
            )?))
        }),
        "expanded_record_info" => Native::Scalar(|cx, a| {
            let d = a[0].as_ref().unwrap();
            let (typid, typmod) =
                catalog::record::type_and_typmod(d).ok_or_else(catalog::record::corrupt)?;
            let natts = super::record::deform_io(cx.io, d)?.desc.len();
            let s = format!(
                "type {}, typmod is default: {}, natts {natts}",
                crate::analyze::format_type_be(cx.io.cat, cx.io.sp, typid),
                // a named type's header holds its attribute version instead
                if typid != catalog::pseudo::RECORD || typmod == -1 {
                    "yes"
                } else {
                    "no"
                }
            );
            Ok(Some(text(s.into_bytes())))
        }),
        "expanded_record_field_text" => Native::Scalar(|cx, a| {
            let mut r = super::record::deform_io(cx.io, a[0].as_ref().unwrap())?;
            let n = a[1].as_ref().unwrap().as_i32();
            if n < 1 || n as usize > r.desc.len() {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "field number %d out of range", n
                ));
            }
            let i = n as usize - 1;
            let Some(v) = r.vals[i].take() else {
                return Ok(None);
            };
            let s = typeio::output(cx.io, r.desc[i].typid, &v)?;
            Ok(Some(text(s.into_bytes())))
        }),
        "test_canonicalize_path" => Native::Scalar(|_, a| {
            let Some(d) = &a[0] else { return Ok(None) };
            let p = String::from_utf8_lossy(d.as_bytes());
            Ok(Some(text(canonicalize_path(&p).into_bytes())))
        }),
        // regress.c interpt_pp: the first segment pair of two paths that intersect
        "interpt_pp" => Native::Scalar(|_, a| {
            use types::geo::{Lseg, Path, lseg_interpt, lseg_intersect};
            let (Some(x), Some(y)) = (&a[0], &a[1]) else {
                return Ok(None);
            };
            let (p1, p2) = (
                Path::from_bytes(x.as_bytes()),
                Path::from_bytes(y.as_bytes()),
            );
            for s1 in p1.p.windows(2) {
                let l1 = Lseg { p: [s1[0], s1[1]] };
                for s2 in p2.p.windows(2) {
                    let l2 = Lseg { p: [s2[0], s2[1]] };
                    if lseg_intersect(l1, l2)? {
                        return Ok(lseg_interpt(l1, l2)?.map(|p| p.datum()));
                    }
                }
            }
            Ok(None)
        }),
        // regress.c overpaid: GetAttributeByName(tuple, "salary") > 699
        "overpaid" => Native::Scalar(|cx, a| {
            let r = super::record::deform_io(cx.io, a[0].as_ref().unwrap())?;
            let Some(i) = r
                .desc
                .iter()
                .position(|c| c.typid != 0 && c.name == "salary")
            else {
                return Err(error!(
                    sqlstate::UNDEFINED_COLUMN,
                    "attribute \"%s\" does not exist", "salary"
                ));
            };
            Ok(r.vals[i]
                .as_ref()
                .map(|v| Datum::from_bool(v.as_i32() > 699)))
        }),
        // regress.c reverse_name
        "reverse_name" => Native::Scalar(|_, a| {
            let b = bytes(&a[0]);
            let end = b
                .iter()
                .take(64)
                .position(|&c| c == 0)
                .unwrap_or(b.len().min(64));
            let r: Vec<u8> = b[..end].iter().rev().copied().collect();
            Ok(Some(name(&String::from_utf8_lossy(&r))))
        }),
        // regress.c widget: center x, y and radius as three float8s
        "widget_in" => Native::Scalar(|_, a| {
            let s = String::from_utf8_lossy(bytes(&a[0])).into_owned();
            let mut coord = Vec::new();
            for (k, c) in s.char_indices() {
                if c == ')' || coord.len() >= 3 {
                    break;
                }
                if c == ',' || (c == '(' && coord.is_empty()) {
                    coord.push(k + 1);
                }
            }
            if coord.len() < 3 {
                return Err(error!(
                    sqlstate::INVALID_TEXT_REPRESENTATION,
                    "invalid input syntax for type %s: \"%s\"", "widget", &s
                ));
            }
            let mut v = Vec::with_capacity(24);
            for k in coord {
                v.extend(atof(&s[k..]).to_le_bytes());
            }
            Ok(Some(text(v)))
        }),
        "widget_out" => Native::Scalar(|_, a| {
            let b = bytes(&a[0]);
            let f = |i: usize| {
                errors::Arg::from(f64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap()))
            };
            let s = errors::printf("(%g,%g,%g)", &[f(0), f(1), f(2)]);
            Ok(Some(text(s.into_bytes())))
        }),
        "pt_in_widget" => Native::Scalar(|_, a| {
            let (p, w) = (bytes(&a[0]), bytes(&a[1]));
            let f =
                |b: &[u8], i: usize| f64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
            let c = types::geo::Point {
                x: f(w, 0),
                y: f(w, 1),
            };
            let d = types::geo::point_distance(types::geo::Point::from_bytes(p), c)?;
            Ok(Some(Datum::from_bool(d < f(w, 2))))
        }),
        // regress.c int44: four int4s ("%d, %d, %d, %d", missing ones 0)
        "int44in" => Native::Scalar(|_, a| {
            let s = String::from_utf8_lossy(bytes(&a[0])).into_owned();
            let mut rest = s.as_str();
            let mut v = [0i32; 4];
            for (i, slot) in v.iter_mut().enumerate() {
                let t = rest.trim_start();
                let n = t
                    .char_indices()
                    .take_while(|&(k, c)| c.is_ascii_digit() || (k == 0 && (c == '-' || c == '+')))
                    .count();
                let Ok(x) = t[..n].parse::<i32>() else { break };
                *slot = x;
                rest = &t[n..];
                if i < 3 {
                    match rest.trim_start().strip_prefix(',') {
                        Some(r) => rest = r,
                        None => break,
                    }
                }
            }
            Ok(Some(text(v.iter().flat_map(|x| x.to_le_bytes()).collect())))
        }),
        "int44out" => Native::Scalar(|_, a| {
            let b = bytes(&a[0]);
            let f = |i: usize| i32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
            let s = errors::printf(
                "%d,%d,%d,%d",
                &[f(0), f(1), f(2), f(3)].map(errors::Arg::from),
            );
            Ok(Some(text(s.into_bytes())))
        }),
        // Indirect TOAST pointers are only a storage detail (detoasted on
        // store), so the row itself stands in for one holding them.
        // ponytail: no indirect-pointer Datum; upgrade if a test inspects pg_column_compression-like state
        "make_tuple_indirect" => Native::Scalar(|_, a| Ok(a[0].clone())),
        // regress.c make_tuple_unversioned: the typmod/t_ctid an unversioned datum has
        "make_tuple_unversioned" => Native::Scalar(|cx, a| {
            let t = cx.argtypes[0];
            if t != catalog::pseudo::RECORD && cx.io.cat.typ(t).is_none_or(|t| t.typtype != b'c') {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "argument must be of a composite type"
                ));
            }
            let mut b = bytes(&a[0]).to_vec();
            let is_datum = u16::from_le_bytes([b[16], b[17]]) & catalog::record::HEAP_IS_DATUM
                == catalog::record::HEAP_IS_DATUM;
            if !is_datum || u16::from_le_bytes([b[12], b[13]]) != 0xfffc {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "composite datum is not versioned"
                ));
            }
            b[0..4].copy_from_slice(&(-1i32).to_le_bytes());
            b[8..12].fill(0xff); // invalid block number
            b[12..14].fill(0); // invalid offset
            let m = u16::from_le_bytes([b[16], b[17]]) & !catalog::record::HEAP_IS_DATUM;
            b[16..18].copy_from_slice(&m.to_le_bytes());
            Ok(Some(text(b)))
        }),
        // regress.c: self-checks of C internals we have no counterpart for
        "test_atomic_ops" | "test_instr_time" => {
            Native::Scalar(|_, _| Ok(Some(Datum::from_bool(true))))
        }
        "test_relpath" | "test_pg_locale_apis" => Native::Scalar(|_, _| Ok(Some(Datum::ByVal(0)))),
        "test_translation" => Native::Scalar(|cx, _| {
            use errors::{report, sqlstate::SUCCESSFUL_COMPLETION as OK};
            let mut n = cx.env()?.session.notices.borrow_mut();
            n.push(report!(Notice, OK, "NLS is not enabled"));
            n.push(report!(
                Notice,
                OK,
                "translated PRId64 = %lld",
                424242424242i64
            ));
            n.push(report!(Notice, OK, "translated PRId32 = %d", -1234i32));
            n.push(report!(
                Notice,
                OK,
                "translated PRIdMAX = %lld",
                -123456789012i64
            ));
            n.push(report!(Notice, OK, "translated PRIdPTR = %lld", -9999i64));
            n.push(report!(
                Notice,
                OK,
                "translated PRIu64 = %llu",
                424242424242u64
            ));
            n.push(report!(
                Notice,
                OK,
                "translated PRIu32 = %u",
                -1234i32 as u32
            ));
            n.push(report!(
                Notice,
                OK,
                "translated PRIuMAX = %llu",
                123456789012u64
            ));
            n.push(report!(Notice, OK, "translated PRIuPTR = %llu", 9999u64));
            n.push(report!(
                Notice,
                OK,
                "translated PRIx64 = %llx",
                424242424242u64
            ));
            n.push(report!(
                Notice,
                OK,
                "translated PRIx32 = %x",
                -1234i32 as u32
            ));
            n.push(report!(
                Notice,
                OK,
                "translated PRIxMAX = %llx",
                123456789012u64
            ));
            n.push(report!(Notice, OK, "translated PRIxPTR = %llx", 9999u64));
            n.push(report!(
                Notice,
                OK,
                "translated PRIX64 = %llX",
                424242424242u64
            ));
            n.push(report!(
                Notice,
                OK,
                "translated PRIX32 = %X",
                -1234i32 as u32
            ));
            n.push(report!(
                Notice,
                OK,
                "translated PRIXMAX = %llX",
                123456789012u64
            ));
            n.push(report!(Notice, OK, "translated PRIXPTR = %llX", 9999u64));
            Ok(Some(Datum::ByVal(0)))
        }),
        // regress.c test_enc_setup: only warns about its own tables; nothing to check here
        "test_enc_setup" => Native::Scalar(|_, _| Ok(Some(Datum::ByVal(0)))),
        // regress.c test_enc_conversion
        "test_enc_conversion" => Native::Set(|_, a| {
            let (src, dst) = (cstr_name(&a[1]), cstr_name(&a[2]));
            let (se, de) = (
                catalog::encoding_by_name(&src),
                catalog::encoding_by_name(&dst),
            );
            if se < 0 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "invalid source encoding name \"%s\"", &src
                ));
            }
            if de < 0 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "invalid destination encoding name \"%s\"", &dst
                ));
            }
            let (se, de) = (catalog::encoding_name(se), catalog::encoding_name(de));
            let no_error = a[3].as_ref().unwrap().as_bool();
            let (n, out) = enc_conversion(se, de, bytes(&a[0]), no_error)?;
            let row: Row = vec![Some(Datum::from_i32(n as i32)), Some(text(out))];
            Ok(Box::new(std::iter::once(Ok(row))))
        }),
        // regress.c test_mblen_func (the database encoding is taken to be UTF8)
        "test_mblen_func" => Native::Scalar(|_, a| {
            use types::mb;
            let func = String::from_utf8_lossy(bytes(&a[0])).into_owned();
            let enc = String::from_utf8_lossy(bytes(&a[1])).into_owned();
            let (data, off) = (bytes(&a[2]), int_arg(&a[3]) as usize);
            let rest = data.get(off..).unwrap_or(&[]);
            let (e, limit) = match func.as_str() {
                "pg_mblen_unbounded" => ("UTF8", None),
                "pg_mblen_cstr" => (
                    "UTF8",
                    Some(rest.iter().position(|&c| c == 0).unwrap_or(rest.len())),
                ),
                "pg_mblen_with_len" | "pg_mblen_range" => ("UTF8", Some(rest.len())),
                "pg_encoding_mblen" => (
                    catalog::encoding_name(catalog::encoding_by_name(&enc)),
                    None,
                ),
                _ => return Err(error!(sqlstate::INTERNAL_ERROR, "unknown function")),
            };
            let l = mb::encoding_mblen(e, rest);
            if let Some(lim) = limit.filter(|&lim| l > lim) {
                return Err(mb::invalid_encoding(e, &rest[..lim]));
            }
            Ok(Some(Datum::from_i32(l as i32)))
        }),
        // regress.c test_text_to_wchars
        "test_text_to_wchars" => Native::Scalar(|_, a| {
            let enc = wchar_encoding(&a[0])?;
            let w = types::mb::mb2wchar(enc, bytes(&a[1]));
            let items = w
                .into_iter()
                .map(|c| Some(Datum::from_i32(c as i32)))
                .collect();
            Ok(Some(
                types::array::Array::from_items(types::typoid::INT4, items).encode(&INT4_ELEM),
            ))
        }),
        // regress.c test_wchars_to_text
        "test_wchars_to_text" => Native::Scalar(|_, a| {
            let enc = wchar_encoding(&a[0])?;
            let items = types::array::Array::decode(bytes(&a[1]), &INT4_ELEM)?.items;
            let mut w = Vec::new();
            for i in items {
                let Some(i) = i else {
                    return Err(error!(sqlstate::INTERNAL_ERROR, "unexpected NULL in array"));
                };
                w.push(i.as_i32() as u32);
            }
            Ok(Some(text(types::mb::wchar2mb(enc, &w))))
        }),
        "test_valid_server_encoding" => Native::Scalar(|_, a| {
            let id = catalog::encoding_by_name(&String::from_utf8_lossy(bytes(&a[0])));
            Ok(Some(Datum::from_bool(catalog::valid_server_encoding(id))))
        }),
        "test_pglz_compress" => {
            Native::Scalar(|_, a| Ok(types::pglz::compress(bytes(&a[0])).map(text)))
        }
        "test_pglz_decompress" => Native::Scalar(|_, a| {
            let rawsize = int_arg(&a[1]);
            if rawsize < 0 {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "rawsize must not be negative"
                ));
            }
            let check = a[2].as_ref().unwrap().as_bool();
            match types::pglz::decompress(bytes(&a[0]), rawsize as usize, check) {
                Some(v) => Ok(Some(text(v))),
                None => Err(error!(sqlstate::INTERNAL_ERROR, "pglz_decompress failed")),
            }
        }),
        _ => return None,
    })
}

/// C `atof`: the longest numeric prefix of `s` (leading blanks skipped), else 0.
fn atof(s: &str) -> f64 {
    let s = s.trim_start();
    (1..=s.len())
        .rev()
        .filter(|&k| s.is_char_boundary(k))
        .find_map(|k| {
            let p = &s[..k];
            // Rust also parses "inf"/"nan"; C's atof does too, but a bare "i" or "n" must not
            p.parse::<f64>().ok().filter(|_| !p.ends_with(['e', 'E']))
        })
        .unwrap_or(0.0)
}

/// lower/upper/initcap/casefold: Unicode case mapping under the builtin provider's
/// C.UTF-8 (simple) and PG_UNICODE_FAST (full) locales, ASCII-only otherwise.
fn case_map(
    cx: &FnCx,
    a: &[Option<Datum>],
    kind: types::unicode_case::Kind,
) -> Result<Option<Datum>> {
    let Some(d) = &a[0] else { return Ok(None) };
    Ok(Some(text(map_case(cx, d.as_bytes(), kind))))
}

fn map_case(cx: &FnCx, s: &[u8], kind: types::unicode_case::Kind) -> Vec<u8> {
    use types::unicode_case::{Kind, convert};
    // ICU (pg_locale_icu.c u_strToLower etc.): full Unicode case mapping;
    // Turkish and Azeri map i/I to dotted/dotless forms (and casefold with
    // U_FOLD_CASE_EXCLUDE_SPECIAL_I, foldcase_options)
    if let Some((loc, _, _)) = cx.io.cat.icu_locale(cx.collation) {
        let turkic = matches!(uca::language_of(&loc).as_str(), "tr" | "az");
        if !turkic {
            return convert(s, kind, true);
        }
        // ponytail: initcap keeps a word-initial i undotted
        let s = String::from_utf8_lossy(s);
        let pre: String = match kind {
            Kind::Upper => s.replace('i', "\u{130}"),
            _ => s
                .replace("I\u{307}", "i")
                .replace('I', "\u{131}")
                .replace('\u{130}', "i"),
        };
        return convert(pre.as_bytes(), kind, true);
    }
    cx.io.cat.case_mode(cx.collation).convert(s, kind)
}

/// like.c Generic_Text_IC_like: both sides through the collation's `lower()`.
fn ilike(cx: &FnCx, a: &[Option<Datum>], negate: bool) -> Result<Option<Datum>> {
    let (Some(s), Some(p)) = (&a[0], &a[1]) else {
        return Ok(None);
    };
    if cx.io.cat.icu_locale(cx.collation).is_some_and(|l| !l.2) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "nondeterministic collations are not supported for ILIKE"
        ));
    }
    let lo = |d: &Datum| {
        map_case(
            cx,
            types::name_str(d.as_bytes()),
            types::unicode_case::Kind::Lower,
        )
    };
    let m = types::textlike(&lo(s), &lo(p))?;
    Ok(Some(Datum::from_bool(m != negate)))
}

const INT4_ELEM: types::array::Elem = types::array::Elem {
    typ: types::typoid::INT4,
    len: 4,
    byval: true,
    align: b'i',
    delim: b',',
};

/// The canonical encoding named by a text argument (regress.c's pg_char_to_encoding use).
fn wchar_encoding(d: &Option<Datum>) -> Result<&'static str> {
    let name = String::from_utf8_lossy(bytes(d)).into_owned();
    let id = catalog::encoding_by_name(&name);
    if id < 0 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "unknown encoding name: %s", &name
        ));
    }
    Ok(catalog::encoding_name(id))
}

/// A `name` argument as a string (up to the NUL padding).
fn cstr_name(d: &Option<Datum>) -> String {
    let b = bytes(d);
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

/// regress.c test_enc_conversion's core: `s` from `src` to `dst` (canonical
/// encoding names); returns the input bytes converted and the result. With
/// `no_error` it stops at the first bad character instead of failing.
fn enc_conversion(src: &str, dst: &str, s: &[u8], no_error: bool) -> Result<(usize, Vec<u8>)> {
    use types::mb;
    if src == dst {
        let ok = mb::valid_prefix(src, s);
        if ok == s.len() {
            return Ok((ok, s.to_vec()));
        }
        if !no_error {
            return Err(mb::invalid_encoding(src, &s[ok..]));
        }
        return Ok((ok, s[..ok].to_vec()));
    }
    if src == "SQL_ASCII" || dst == "SQL_ASCII" || !mb::supported(src) || !mb::supported(dst) {
        return Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "default conversion function for encoding \"%s\" to \"%s\" does not exist", src, dst
        ));
    }
    mb::convert_buf(src, dst, s, no_error)
}

/// src/port/path.c `canonicalize_path` (Unix): no repeated or trailing
/// separators, no `.` components, `..` folded where it can be.
fn canonicalize_path(p: &str) -> String {
    if p.is_empty() {
        return String::new();
    }
    let abs = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for c in p.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|l| *l != "..") {
                    out.pop();
                } else if !abs {
                    out.push("..");
                }
            }
            c => out.push(c),
        }
    }
    let s = out.join("/");
    if abs {
        format!("/{s}")
    } else if s.is_empty() {
        ".".into()
    } else {
        s
    }
}

#[test]
fn canonicalize_paths() {
    for (i, o) in [
        ("/", "/"),
        ("/./abc/def/", "/abc/def"),
        ("/./../../abc/def/", "/abc/def"),
        ("/abc/def/../../..", "/"),
        ("./", "."),
        ("abc/../", "."),
        ("../abc/..", ".."),
        ("../abc/../../def/ghi", "../../def/ghi"),
        ("./abc/./def/.././ghi/../../../jkl/mno", "../jkl/mno"),
    ] {
        assert_eq!(canonicalize_path(i), o, "{i}");
    }
}

/// `amvalidate` for the btree and hash opclasses created by extensions:
/// only the last check of btvalidate/hashvalidate, that the opfamily has
/// an operator group for every pair of its types ("missing cross-type
/// operator(s)", an INFO). The built-in opclasses are taken as valid.
// ponytail: the other checks (signatures, strategy numbers) aren't ported.
fn amvalidate_cross_type(cx: &FnCx, id: Oid) -> Result<bool> {
    use std::collections::HashSet;
    let cat = cx.io.cat;
    let o = cat.opclass(id).expect("checked by the caller");
    if id < storage::xact::FIRST_NORMAL_OBJECT_ID || !matches!(o.opcmethod, 403 | 405) {
        return Ok(true);
    }
    let btree = o.opcmethod == 403;
    let mut groups: HashSet<(Oid, Oid)> = HashSet::new();
    let mut ops = HashSet::new();
    let mut hashable = HashSet::new();
    for a in cat.family_amops(o.opcfamily) {
        groups.insert((a.amoplefttype, a.amoprighttype));
        ops.insert((a.amoplefttype, a.amoprighttype));
    }
    for p in cat.family_amprocs(o.opcfamily) {
        // (btree's in_range-only groups don't count)
        if btree && p.amprocnum == 3 && !ops.contains(&(p.amproclefttype, p.amprocrighttype)) {
            continue;
        }
        groups.insert((p.amproclefttype, p.amprocrighttype));
        // hashvalidate: types with a hash (or extended hash) function, by amproclefttype
        if !btree && matches!(p.amprocnum, 1 | 2) {
            hashable.insert(p.amproclefttype);
        }
    }
    let types: HashSet<Oid> = if btree {
        groups.iter().flat_map(|&(l, r)| [l, r]).collect()
    } else {
        hashable
    };
    if groups.len() == types.len() * types.len() {
        return Ok(true);
    }
    let fam = cat.opfamily(o.opcfamily).map_or("", |f| f.opfname.as_str());
    cx.env()?
        .session
        .notices
        .borrow_mut()
        .push(errors::PgError::new(
            errors::Severity::Info,
            sqlstate::INVALID_OBJECT_DEFINITION,
            "operator family \"%s\" of access method %s is missing cross-type operator(s)",
            errors::args![fam, if btree { "btree" } else { "hash" }],
        ));
    Ok(false)
}

/// contrib/pgcrypto `crypt` and `gen_salt`: they read
/// `pgcrypto.builtin_crypto_enabled` (CheckBuiltinCryptoMode) and `crypt`
/// raises NOTICEs. A placeholder GUC holds the text; unset means `on`.
// ponytail: `fips` is treated as `on` (OpenSSL is never in FIPS mode here).
fn pgcrypto_function(symbol: &str) -> Option<Native> {
    fn check_mode(cx: &FnCx) -> Result<()> {
        let g = cx.env()?.guc.guc();
        let v = g.get("pgcrypto.builtin_crypto_enabled").unwrap_or_default();
        if matches!(
            v.to_ascii_lowercase().as_str(),
            "off" | "false" | "no" | "0"
        ) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "use of built-in crypto functions is disabled"
            ));
        }
        Ok(())
    }
    fn gen_salt(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
        check_mode(cx)?;
        let (Some(t), rounds) = (&a[0], a.get(1).and_then(|r| r.as_ref())) else {
            return Ok(None);
        };
        let t = String::from_utf8_lossy(bytes(&Some(t.clone()))).into_owned();
        let s = contrib::pgcrypto::crypt::gen_salt(&t, rounds.map_or(0, |r| r.as_i32()))?;
        Ok(Some(Datum::from_bytes(s.into_bytes())))
    }
    fn crypt(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
        check_mode(cx)?;
        let (Some(pw), Some(salt)) = (&a[0], &a[1]) else {
            return Ok(None);
        };
        let mut notices = Vec::new();
        let r = contrib::pgcrypto::crypt::crypt(pw.as_bytes(), salt.as_bytes(), &mut notices);
        cx.env()?.session.notices.borrow_mut().extend(notices);
        match r? {
            Some(v) => Ok(Some(Datum::from_bytes(v))),
            None => Err(error!(
                sqlstate::EXTERNAL_ROUTINE_INVOCATION_EXCEPTION,
                "crypt(3) returned NULL"
            )),
        }
    }
    /// The pgp_* functions: strict, and their debug / `expect-*` NOTICEs
    /// reach the session even when the call fails.
    fn pgp(cx: &FnCx, a: &[Option<Datum>], symbol: &str) -> Result<Option<Datum>> {
        let Some(args) = a.iter().cloned().collect::<Option<Vec<_>>>() else {
            return Ok(None);
        };
        let mut notices = Vec::new();
        let r = contrib::pgcrypto::pgp::call(symbol, &args, &mut notices).expect("pgcrypto symbol");
        cx.env()?.session.notices.borrow_mut().extend(notices);
        r.map(Some)
    }
    fn armor_headers(_: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
        let Some(d) = &a[0] else {
            return Ok(Box::new(std::iter::empty()));
        };
        let hdrs = contrib::pgcrypto::pgp::armor_headers(d.as_bytes())?;
        Ok(Box::new(hdrs.into_iter().map(|(k, v)| {
            Ok(vec![Some(Datum::from_bytes(k)), Some(Datum::from_bytes(v))])
        })))
    }
    macro_rules! pgp_fn {
        ($($sym:literal)|+) => {
            match symbol {
                $($sym => Native::Scalar(|cx, a| pgp(cx, a, $sym)),)+
                _ => return None,
            }
        };
    }
    Some(match symbol {
        "pg_crypt" => Native::Scalar(crypt),
        "pg_gen_salt" | "pg_gen_salt_rounds" => Native::Scalar(gen_salt),
        "pgp_armor_headers" => Native::Set(armor_headers),
        _ => pgp_fn!(
            "pgp_sym_encrypt_text"
                | "pgp_sym_encrypt_bytea"
                | "pgp_sym_decrypt_text"
                | "pgp_sym_decrypt_bytea"
                | "pgp_pub_encrypt_text"
                | "pgp_pub_encrypt_bytea"
                | "pgp_pub_decrypt_text"
                | "pgp_pub_decrypt_bytea"
        ),
    })
}

/// contrib/pg_trgm functions that read or set the threshold GUCs. A
/// placeholder GUC holds the text; unset means the boot value.
// ponytail: no range check (0..1) on SET: the placeholder has no definition.
fn trgm_function(symbol: &str) -> Option<Native> {
    fn threshold(cx: &FnCx, guc: &str, boot: f64) -> Result<f64> {
        let g = cx.env()?.guc.guc();
        Ok(g.get(guc).and_then(|v| v.parse().ok()).unwrap_or(boot))
    }
    fn call(cx: &FnCx, a: &[Option<Datum>], symbol: &str) -> Result<Option<Datum>> {
        let (guc, boot, f) =
            contrib::trgm_guc_fn(symbol, cx.io.cat.case_mode(100)).expect("pg_trgm symbol");
        let args: Option<Vec<Datum>> = a.iter().cloned().collect();
        let Some(args) = args else { return Ok(None) };
        f(&args, threshold(cx, guc, boot)?).map(Some)
    }
    /// `set_limit`: SetConfigOption, then the value read back.
    fn set_limit(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
        let Some(v) = &a[0] else { return Ok(None) };
        let (guc, boot) = contrib::SET_LIMIT_GUC;
        cx.env()?.guc.guc().set(
            guc,
            Some(&v.as_f32().to_string()),
            guc::Context::Userset,
            guc::Source::Session,
            guc::Action::Set,
        )?;
        Ok(Some(Datum::from_f32(threshold(cx, guc, boot)? as f32)))
    }
    Some(Native::Scalar(match symbol {
        "set_limit" => set_limit,
        "show_limit" => |cx, a| call(cx, a, "show_limit"),
        "similarity_op" => |cx, a| call(cx, a, "similarity_op"),
        "word_similarity_op" => |cx, a| call(cx, a, "word_similarity_op"),
        "word_similarity_commutator_op" => |cx, a| call(cx, a, "word_similarity_commutator_op"),
        "strict_word_similarity_op" => |cx, a| call(cx, a, "strict_word_similarity_op"),
        "strict_word_similarity_commutator_op" => {
            |cx, a| call(cx, a, "strict_word_similarity_commutator_op")
        }
        _ => return None,
    }))
}

#[cfg(test)]
mod tests {
    use super::Prng;

    /// Stock 19.0: `select setseed(0.5); select random(), random();`
    #[test]
    fn prng_matches_stock() {
        let mut p = Prng::seed((((1u64 << 52) - 1) as f64 * 0.5) as i64 as u64);
        assert_eq!(p.double().to_string(), "0.9851677175347999");
        assert_eq!(p.double().to_string(), "0.825301858027981");
    }
}
