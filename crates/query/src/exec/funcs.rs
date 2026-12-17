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
    /// A set-returning function of an extension ([`ext::Function::WithCxSet`]).
    ExtSet(crate::funccmds::ExtSetFn),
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
    cache.bytes = cx.io.cat.encoding() == "SQL_ASCII"; // P1-350f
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
    cache.bytes = cx.io.cat.encoding() == "SQL_ASCII"; // P1-350f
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

fn server_time(
    cx: &FnCx,
    f: impl Fn(&crate::pgstat::StatsHub) -> &std::sync::atomic::AtomicI64,
) -> Option<Datum> {
    let h = cx.env().ok()?.session.stats_hub.as_ref()?;
    let t = f(h).load(std::sync::atomic::Ordering::Relaxed);
    (t != 0).then(|| Datum::from_i64(t))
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
        // matches src/backend/commands/collationcmds.c pg_database_collation_actual_version
        "pg_database_collation_actual_version" => Scalar(|cx, a| {
            let Some(oid) = a[0].as_ref().map(|d| d.as_oid()) else {
                return Ok(None);
            };
            let Some(d) = cx.io.cat.database(oid) else {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "database with OID %u does not exist", oid
                ));
            };
            let loc = match d.datlocprovider {
                b'c' => d.datcollate.clone(),
                _ => d.datlocale.clone().unwrap_or_default(),
            };
            let v = crate::collationcmds::actual_version(cx.io.cat, d.datlocprovider, &loc)?;
            Ok(v.map(|v| text(v.into_bytes())))
        }),
        "pg_import_system_collations" => Scalar(|cx, a| {
            let n = crate::collationcmds::import_system_collations(
                &cx.env()?,
                a[0].as_ref().unwrap().as_oid(),
            )?;
            Ok(Some(Datum::from_i32(n)))
        }),
        // matches src/backend/catalog/catalog.c pg_stop_making_pinned_objects
        // (only a standalone backend may: initdb)
        "pg_stop_making_pinned_objects" => Scalar(|cx, _| {
            cx.env()?.xact.cluster().stop_generating_pinned_oids()?;
            Ok(Some(Datum::ByVal(0)))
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
        "repeat" => Scalar(repeat),
        "replace_text" => Scalar(replace_text),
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
            let vx = Vxids::new(s);
            let me = vx.of(s.backend_pid);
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
                        me.clone(),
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
                me.clone(),
                None,
                None,
                None,
                None,
                me.clone(),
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
                r[10] = me.clone();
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
                        me.clone(),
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
                            r[10] = me.clone();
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
                    &vx,
                ))
                .chain(predicate_locks(cx, cx.env()?.xact, &vx))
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
        // waitfuncs.c pg_isolation_test_session_is_blocked
        "pg_isolation_test_session_is_blocked" => Scalar(|cx, a| {
            let pid = a[0].as_ref().unwrap().as_i32();
            // (wait event type InjectionPoint)
            let c = cx.env()?.xact.cluster();
            if c.injection_points().waiting(pid).is_some() {
                return Ok(Some(Datum::from_bool(true)));
            }
            let arr = a[1].as_ref().unwrap();
            let items = types::array::Array::decode(arr.as_bytes(), &INT4_ELEM)?.items;
            if items.iter().any(Option::is_none) {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "array must not contain nulls"
                ));
            }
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
            let ecx = crate::funccmds::ExtCx::new(Some(cx.io));
            let c = env.xact.cluster();
            let g = crate::ginutil::gin_info(cat, c, relid, &ecx)?;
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
        // xlogfuncs.c pg_switch_wal
        "pg_switch_wal" => Scalar(|cx, _| {
            let lsn = cx.env()?.xact.cluster().switch_wal()?;
            Ok(Some(Datum::from_i64(lsn as i64)))
        }),
        // miscadmin.h GetSystemUser (NULL under trust)
        "system_user" => Scalar(|cx, _| {
            Ok(cx
                .env()?
                .session
                .system_user
                .as_deref()
                .map(|s| Datum::from_bytes(s.as_bytes())))
        }),
        // misc.c pg_postmaster_start_time, pg_conf_load_time (set by the server)
        "pg_postmaster_start_time" => Scalar(|cx, _| Ok(server_time(cx, |h| &h.postmaster_start))),
        "pg_conf_load_time" => Scalar(|cx, _| Ok(server_time(cx, |h| &h.conf_load))),
        "pg_rotate_logfile" => Scalar(|cx, _| {
            // signalfuncs.c pg_rotate_logfile
            let env = cx.env()?;
            let on = env.guc.guc().bool("logging_collector");
            if on
                && env
                    .session
                    .signal
                    .as_ref()
                    .is_some_and(|f| f(0, crate::Sig::RotateLog))
            {
                return Ok(Some(Datum::from_bool(true)));
            }
            env.session.notices.borrow_mut().push(errors::report!(
                Warning,
                sqlstate::WARNING,
                "rotation not possible because log collection not active"
            ));
            Ok(Some(Datum::from_bool(false)))
        }),
        // signalfuncs.c
        "pg_reload_conf" => Scalar(|cx, _| {
            let env = cx.env()?;
            if env
                .session
                .signal
                .as_ref()
                .is_some_and(|f| f(0, crate::Sig::Reload))
            {
                return Ok(Some(Datum::from_bool(true)));
            }
            env.session.notices.borrow_mut().push(errors::report!(
                Warning,
                sqlstate::WARNING,
                "failed to send signal to postmaster: %m",
                "No such process"
            ));
            Ok(Some(Datum::from_bool(false)))
        }),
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
            let dir = crate::extension::dirs_of(&cx.env()?.guc.guc());
            let rows = crate::extension::available_extensions(&dir)?;
            Ok(Box::new(rows.into_iter().map(Ok)))
        }),
        "pg_available_extension_versions" => Set(|cx, _| {
            let dir = crate::extension::dirs_of(&cx.env()?.guc.guc());
            let rows = crate::extension::available_extension_versions(&dir)?;
            Ok(Box::new(rows.into_iter().map(Ok)))
        }),
        "pg_extension_update_paths" => Set(|cx, a| {
            let dir = crate::extension::dirs_of(&cx.env()?.guc.guc());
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
        // hashes of the stored bytes (P1-350a, types::encoded_hash)
        "hashtext" => Scalar(|cx, a| enc_hash(cx, "hashtext", a)),
        "hashtextextended" => Scalar(|cx, a| enc_hash(cx, "hashtextextended", a)),
        "hashbpchar" => Scalar(|cx, a| enc_hash(cx, "hashbpchar", a)),
        "hashbpcharextended" => Scalar(|cx, a| enc_hash(cx, "hashbpcharextended", a)),
        "hashname" => Scalar(|cx, a| enc_hash(cx, "hashname", a)),
        "hashnameextended" => Scalar(|cx, a| enc_hash(cx, "hashnameextended", a)),
        // jsonb ordering and hashes of the stored bytes (P1-350b)
        "jsonb_lt" => Scalar(|cx, a| enc_hash(cx, "jsonb_lt", a)),
        "jsonb_le" => Scalar(|cx, a| enc_hash(cx, "jsonb_le", a)),
        "jsonb_gt" => Scalar(|cx, a| enc_hash(cx, "jsonb_gt", a)),
        "jsonb_ge" => Scalar(|cx, a| enc_hash(cx, "jsonb_ge", a)),
        "jsonb_cmp" => Scalar(|cx, a| enc_hash(cx, "jsonb_cmp", a)),
        "jsonb_hash" => Scalar(|cx, a| enc_hash(cx, "jsonb_hash", a)),
        "jsonb_hash_extended" => Scalar(|cx, a| enc_hash(cx, "jsonb_hash_extended", a)),
        // matches src/backend/utils/adt/varlena.c md5_text
        "md5_text" => Scalar(|cx, a| {
            let b = types::mb::to_server(cx.io.cat.encoding(), bytes(&a[0]))?;
            Ok(Some(text(types::md5_hex(&b))))
        }),
        // SQL_ASCII counts bytes, not UTF8 characters (stock: single-byte
        // semantics; text that is not UTF8 can't be held in memory, so
        // substr/left/right/reverse/LIKE/regex stay per character)
        // matches src/backend/utils/adt/varlena.c textlen, bpcharlen, textpos
        "textlen" => Scalar(|_, a| {
            let b = bytes(&a[0]);
            Ok(Some(Datum::from_i32(
                b.iter().position(|&c| c == 0).unwrap_or(b.len()) as i32,
            )))
        }),
        "bpcharlen" => Scalar(|_, a| {
            let b = bytes(&a[0]);
            let n = b.iter().rposition(|&c| c != b' ').map_or(0, |i| i + 1);
            Ok(Some(Datum::from_i32(n as i32)))
        }),
        "textpos" => Scalar(|_, a| {
            let (s, n) = (bytes(&a[0]), bytes(&a[1]));
            let at = if n.is_empty() {
                Some(0)
            } else {
                s.windows(n.len()).position(|w| w == n)
            };
            Ok(Some(Datum::from_i32(at.map_or(0, |i| i as i32 + 1))))
        }),
        // matches src/backend/utils/adt/oracle_compat.c ascii
        "ascii" => Scalar(|cx, a| {
            let enc = cx.io.cat.encoding();
            if enc == "SQL_ASCII" {
                return Ok(Some(Datum::from_i32(
                    bytes(&a[0]).first().map_or(0, |&c| i32::from(c)),
                )));
            }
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
        // SQL_ASCII: the byte n (not UTF8 for n > 127: output drops it, see
        // P1-350f)
        "chr" => Scalar(|cx, a| {
            let enc = cx.io.cat.encoding();
            let n = a[0].as_ref().unwrap().as_i32();
            if enc == "SQL_ASCII" && n > 127 {
                if n > 255 {
                    return Err(error!(
                        sqlstate::PROGRAM_LIMIT_EXCEEDED,
                        "requested character too large for encoding: %u", n as u32
                    ));
                }
                return Ok(Some(text(vec![n as u8])));
            }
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
        // the built-in access methods: crate::amvalidate
        "amvalidate" => Scalar(|cx, a| {
            let id = a[0].as_ref().unwrap().as_oid();
            let Some(o) = cx.io.cat.opclass(id) else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for operator class %u", id
                ));
            };
            // an extension's access method validates its own opclasses
            if let Some(am) = cx.io.cat.index_am(o.opcmethod) {
                let ecx = crate::funccmds::ExtCx::new(Some(cx.io));
                let ok = ext::host::host_result(am.validate(&ecx, id))?;
                return Ok(Some(Datum::from_bool(ok)));
            }
            let Some((ok, infos)) = crate::amvalidate::validate(cx.io, id) else {
                return Ok(Some(Datum::from_bool(true)));
            };
            cx.env()?.session.notices.borrow_mut().extend(infos);
            Ok(Some(Datum::from_bool(ok)))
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
                .or_else(|| super::backupfuncs::native(prosrc))
                .or_else(|| super::slotfuncs::native(prosrc))
                .or_else(|| super::logicalfuncs::native(prosrc))
                .or_else(|| super::sysviewfuncs::native(prosrc))
                .or_else(|| super::adminfuncs::native(prosrc))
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
                .or_else(|| super::originfuncs::native(prosrc))
                .or_else(|| super::upgradefuncs::native(prosrc))
                .or_else(|| super::jsonfuncs::native(prosrc))
                .or_else(|| super::xmlfuncs::native(prosrc))
                .or_else(|| super::xpathfuncs::native(prosrc))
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

/// `CHECK_FOR_INTERRUPTS` for a long builtin: true once the statement is
/// canceled (never outside a running statement).
pub(super) fn canceled<'a>(cx: &'a FnCx) -> impl Fn() -> bool + 'a {
    move || {
        cx.env()
            .is_ok_and(|e| e.cancel.load(std::sync::atomic::Ordering::Relaxed))
    }
}

/// `repeat` (oracle_compat.c): polls for cancel while copying.
fn repeat(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (Some(s), Some(n)) = (&a[0], &a[1]) else {
        return Ok(None);
    };
    types::repeat_cancel(s.as_bytes(), n.as_i32(), &canceled(cx)).map(|r| Some(text(r)))
}

/// `replace` (varlena.c `replace_text`): polls for cancel every few
/// thousand matches; compares under the call's collation if it is
/// nondeterministic.
fn replace_text(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (Some(s), Some(from), Some(to)) = (&a[0], &a[1], &a[2]) else {
        return Ok(None);
    };
    let coll = cx.io.cat.icu_collator(cx.collation).filter(|c| !c.1);
    let eq = |a: &[u8], b: &[u8]| {
        coll.as_ref()
            .unwrap()
            .0
            .compare(&String::from_utf8_lossy(a), &String::from_utf8_lossy(b))
            .is_eq()
    };
    let eq: Option<types::CollEq> = coll.is_some().then_some(&eq);
    let (s, from, to) = (s.as_bytes(), from.as_bytes(), to.as_bytes());
    types::replace_text_cancel(s, from, to, eq, &canceled(cx)).map(|r| Some(text(r)))
}

fn text(b: Vec<u8>) -> Datum {
    Datum::from_bytes(b)
}

fn name(s: &str) -> Datum {
    Datum::from_bytes(types::name_padded(s))
}

/// The bytes of a strict function's argument.
fn enc_hash(cx: &FnCx, name: &str, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let s = types::encoded_hash(name, cx.io.cat.encoding()).expect("hash function");
    let args: Vec<Datum> = a.iter().flatten().cloned().collect();
    s.call(&args).map(Some)
}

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
    // matches src/backend/utils/adt/varlena.c concat_internal; plain arguments are used
    // in place (no clone of the argument row)
    let owned;
    let (a, types) = if cx.variadic {
        let Some(v) = cx.variadic_args(a, 0)? else {
            return Ok(None);
        };
        owned = v;
        (&owned.0[..], &owned.1[..])
    } else {
        (a, cx.argtypes)
    };
    let mut out = Vec::new();
    for (v, t) in a.iter().zip(types) {
        let Some(v) = v else { continue };
        if *t == types::typoid::TEXT || *t == types::typoid::VARCHAR {
            // textout: up to the first NUL
            let b = v.as_bytes();
            let b = &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())];
            types::array::enlarge_string_info(out.len(), b.len())?;
            out.extend_from_slice(b);
        } else {
            let s = typeio::output(cx.io, *t, v)?;
            types::array::enlarge_string_info(out.len(), s.len())?;
            out.extend_from_slice(s.as_bytes());
        }
    }
    Ok(Some(text(out)))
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
    let mut len = 0;
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            types::array::enlarge_string_info(len, sep.len())?;
            len += sep.len();
        }
        types::array::enlarge_string_info(len, p.len())?;
        len += p.len();
    }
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
    let bytes = cx.io.cat.encoding() == "SQL_ASCII";
    Ok(Some(text(types::text_format(
        fmt.as_bytes(),
        &args,
        bytes,
    )?)))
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
    let read_all = crate::varcmds::read_all_settings(cx.io.cat, env.role);
    let rows = env.guc.guc().settings(read_all);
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
fn text_to_table(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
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
                let cancel = canceled(cx);
                while let Some(p) = find(&s[start..], sep) {
                    if fields.len() % 4096 == 4095 && cancel() {
                        return Err(types::regexp::canceled());
                    }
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
    let env = cx.env()?;
    let mut guc = env.guc.guc();
    // matches guc.c GetConfigOptionByName: invisible is an ERROR even
    // with missing_ok
    guc.check_visible(&n, crate::varcmds::read_all_settings(cx.io.cat, env.role))?;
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
    env.session.check_sec_rest(&n)?;
    if let Some(v) = &value {
        let session_user = env.guc.guc().str("session_authorization").to_string();
        crate::varcmds::check_role_setting(
            cx.io.cat,
            env.session.auth_role.get(),
            &session_user,
            &n,
            v,
        )?;
    }
    let superuser = cx.io.cat.authid(env.role).is_some_and(|r| r.rolsuper);
    let mut guc = env.guc.guc();
    // matches commands/variable.c check_transaction_*: a query is running,
    // so FirstSnapshotSet holds
    if let Some(v) = &value {
        crate::varcmds::check_transaction_setting(&guc, env.xact.nest_level() > 0, true, &n, v)?;
    }
    let context = if superuser {
        guc::Context::Suset
    } else {
        crate::varcmds::grant_context(&guc, cx.io.cat, env.role, &n, guc::Context::Userset)
    };
    guc.set(
        &n,
        value.as_deref(),
        context,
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
        // C-language input functions of a library that says so raise ordinary errors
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
            && !crate::funccmds::c_input_is_soft(&cat.rows.libraries, p.probin.as_deref())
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
                e.detail.clone().map(|m| m.render()).and_then(t),
                e.hint.clone().map(|m| m.render()).and_then(t),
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
    prng_in(cx.env()?, f)
}

/// [`prng`] on the session of `env`.
pub(crate) fn prng_in<T>(env: Env, f: impl FnOnce(&mut Prng) -> T) -> Result<T> {
    let cell = &env.session.prng;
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
    // pg_do_encoding_conversion: no conversion from SQL_ASCII, but the
    // result must be valid in the destination encoding
    if src == "SQL_ASCII" && dst != src {
        types::mb::verify(dst, b)?;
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
    vx: &Vxids,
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
                    r[10] = vx.of(l.pid);
                    r[11] = Some(Datum::from_i32(l.pid));
                }
            }
            r[12] = text(crate::lockcmds::mode_name(l.mode));
            r[13] = Some(Datum::from_bool(l.granted));
            r[14] = Some(Datum::from_bool(false));
            Ok(r)
        })
        .chain(vx.others(me).map(|(pid, v)| {
            // lock.c: every backend in a transaction holds its virtualxid
            let mut r: Row = vec![None; 16];
            r[0] = text("virtualxid");
            r[5] = v.clone();
            r[10] = v;
            r[11] = Some(Datum::from_i32(pid));
            r[12] = text("ExclusiveLock");
            r[13] = Some(Datum::from_bool(true));
            r[14] = Some(Datum::from_bool(true));
            Ok(r)
        }))
        .collect()
}

/// The virtual transaction ids (`procnumber/lxid`) of the backends in a
/// transaction, by pid (lock.c `GetLockStatusData`).
pub(crate) struct Vxids(Vec<(i32, Datum)>);

impl Vxids {
    fn new(s: &crate::Session) -> Vxids {
        let v = (s.stats_hub.iter())
            .flat_map(|h| h.backends())
            .filter(|(_, b)| b.vxid_active && b.aux.is_empty())
            .map(|(p, b)| {
                (
                    p,
                    text(format!("{}/{}", b.proc_number, b.lxid).into_bytes()),
                )
            })
            .collect();
        Vxids(v)
    }

    /// NULL if `pid` runs no transaction (an idle backend's session locks).
    fn of(&self, pid: i32) -> Option<Datum> {
        (self.0.iter().find(|v| v.0 == pid)).map(|v| v.1.clone())
    }

    fn others(&self, me: i32) -> impl Iterator<Item = (i32, Option<Datum>)> + '_ {
        (self.0.iter().filter(move |v| v.0 != me)).map(|v| (v.0, Some(v.1.clone())))
    }
}

/// `pg_lock_status`'s SIREAD rows (predicate.c `GetPredicateLockStatusData`),
/// after the others as in stock. Locks name relfilenodes: those of this
/// database's relations are shown as the relation's OID.
fn predicate_locks(cx: &FnCx, x: &storage::Transaction, vx: &Vxids) -> Vec<Result<Row>> {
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
                None => vx.of(pid),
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

/// An auxiliary process (no `BackendPidGetProc` entry); walsenders,
/// autovacuum and logical replication workers are backends.
fn auxiliary(aux: &str) -> bool {
    matches!(
        aux,
        "archiver"
            | "bgwriter"
            | "checkpointer"
            | "startup"
            | "walreceiver"
            | "walsummarizer"
            | "walwriter"
    )
}

/// pg_authid.dat ROLE_PG_SIGNAL_BACKEND.
const ROLE_PG_SIGNAL_BACKEND: Oid = 4200;

/// signalfuncs.c `pg_signal_backend`; the refusal's msgids depend on `sig`.
fn signal_backend(cx: &FnCx, pid: i32, sig: crate::Sig) -> Result<Signal> {
    let env = cx.env()?;
    let cancel = sig == crate::Sig::Cancel;
    let target = (env.session.stats_hub.as_ref())
        .and_then(|h| (h.backends().into_iter()).find(|(p, b)| *p == pid && !auxiliary(b.aux)))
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
    let _w = (env.xact.cluster().io.wait).start(storage::wait_event::PG_SLEEP);
    loop {
        if let Some(end) = &env.session.xact_end {
            end.poll_timeout();
        }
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
        // matches misc.c pg_sleep: WaitLatch takes whole milliseconds, rounded
        // up, so the sleep ends a little after `end` and a statement_timeout
        // armed just before it (timer thread wake-up lag) fires inside the
        // sleep, not in the gap before the next statement
        let ms = left.as_micros().div_ceil(1000) as u64;
        std::thread::sleep(std::time::Duration::from_millis(ms.min(10)));
    }
}

const INT4_ELEM: types::array::Elem = types::array::Elem {
    typ: types::typoid::INT4,
    len: 4,
    byval: true,
    align: b'i',
    delim: b',',
};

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
    let m = types::textlike(&lo(s), &lo(p), cx.io.cat.encoding() == "SQL_ASCII")?;
    Ok(Some(Datum::from_bool(m != negate)))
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
