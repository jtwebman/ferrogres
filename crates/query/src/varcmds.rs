//! SET, RESET and SHOW run by procedural code through SPI
//! (`ExecSetVariableStmt`, `GetPGVariable` in src/backend/utils/misc/guc_funcs.c).
//! The server runs top-level ones itself (it also keeps the current role);
//! the checks both share live here.

use crate::QueryCtx;
use catalog::{CatalogSnapshot, SearchPath};
use errors::{PgError, Result, Severity, error, sqlstate};
use guc::{Action, Context, Guc, SetArg, Source};
use parser::ast::{AConst, Node, Value, VariableSetKind as V, VariableSetStmt};

fn not_implemented() -> PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "this statement is not supported in procedural code yet"
    )
}

/// `parse_bool`: `None` if not a boolean.
pub fn parse_bool(s: &str) -> Option<bool> {
    let s = s.to_ascii_lowercase();
    let prefix = |w: &str, min: usize| s.len() >= min && w.starts_with(&s);
    if prefix("true", 1) || prefix("yes", 1) || prefix("on", 2) || s == "1" {
        Some(true)
    } else if prefix("false", 1) || prefix("no", 1) || prefix("off", 2) || s == "0" {
        Some(false)
    } else {
        None
    }
}

/// An `A_Const` argument of SET (`flatten_set_variable_args`).
pub fn set_arg(n: &Node) -> Result<SetArg> {
    Ok(match n {
        Node::AConst(AConst { val, .. }) => match val {
            None => SetArg::Null,
            Some(Value::Integer(i)) => SetArg::Int(*i),
            Some(Value::Float(s)) => SetArg::Float(s.clone()),
            Some(Value::String(s) | Value::BitString(s)) => SetArg::Str(s.clone()),
            Some(Value::Boolean(b)) => SetArg::Str(b.to_string()),
        },
        // SET TIME ZONE INTERVAL '...' [fields]: through interval_in and
        // back to normalize, as flatten_set_variable_args does.
        Node::TypeCast(tc) => {
            let Node::AConst(AConst {
                val: Some(Value::String(s)),
                ..
            }) = &tc.arg
            else {
                return Err(not_implemented());
            };
            let mods = tc
                .type_name
                .typmods
                .iter()
                .map(|m| match m {
                    Node::AConst(AConst {
                        val: Some(Value::Integer(i)),
                        ..
                    }) => Ok(*i),
                    _ => Err(not_implemented()),
                })
                .collect::<Result<Vec<_>>>()?;
            let typmod = if mods.is_empty() {
                -1
            } else {
                types::datetime::timestamp::intervaltypmodin(&mods)?
            };
            let cfg = types::DateTimeConfig::default();
            let iv = types::datetime::timestamp::interval_in(s, typmod, &cfg)?;
            SetArg::Interval(types::datetime::timestamp::interval_out(&iv, &cfg))
        }
        _ => return Err(not_implemented()),
    })
}

/// The check hooks of `transaction_isolation`, `transaction_read_only`
/// and `transaction_deferrable` (commands/variable.c), which need the
/// transaction state the guc crate doesn't have: `sub`: in a
/// subtransaction; `snap`: a snapshot was taken.
pub fn check_transaction_setting(
    guc: &Guc,
    sub: bool,
    snap: bool,
    name: &str,
    v: &str,
) -> Result<()> {
    let msg = match name.to_ascii_lowercase().as_str() {
        "transaction_isolation" => {
            let v = v.to_ascii_lowercase();
            let levels = [
                "serializable",
                "repeatable read",
                "read committed",
                "read uncommitted",
            ];
            let change = levels.contains(&v.as_str())
                && guc.get("transaction_isolation").as_deref() != Some(&v);
            if change && snap {
                Some("SET TRANSACTION ISOLATION LEVEL must be called before any query")
            } else if change && sub {
                Some("SET TRANSACTION ISOLATION LEVEL must not be called in a subtransaction")
            } else {
                None
            }
        }
        "transaction_read_only" => {
            let to_rw = parse_bool(v) == Some(false) && guc.bool("transaction_read_only");
            if to_rw && sub {
                Some("cannot set transaction read-write mode inside a read-only transaction")
            } else if to_rw && snap {
                Some("transaction read-write mode must be set before any query")
            } else {
                None
            }
        }
        "transaction_deferrable" if parse_bool(v).is_none() => None,
        "transaction_deferrable" if sub => {
            Some("SET TRANSACTION [NOT] DEFERRABLE cannot be called within a subtransaction")
        }
        "transaction_deferrable" if snap => {
            Some("SET TRANSACTION [NOT] DEFERRABLE must be called before any query")
        }
        _ => None,
    };
    match msg {
        Some(m) => Err(PgError::new(
            Severity::Error,
            sqlstate::ACTIVE_SQL_TRANSACTION,
            m,
            vec![],
        )),
        None => Ok(()),
    }
}

/// `check_default_text_search_config` (ts_cache.c): the configuration
/// must exist, and the value is stored schema-qualified. `Some` is the
/// value to store.
pub fn check_ts_config_setting(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    name: &str,
    v: &str,
) -> Result<Option<String>> {
    if !name.eq_ignore_ascii_case("default_text_search_config") {
        return Ok(None);
    }
    let cfg = guc::split_identifier_string(v, b'.', cat.encoding())
        .filter(|n| !n.is_empty())
        .and_then(|n| {
            let refs: Vec<&str> = n.iter().map(String::as_str).collect();
            cat.ts_config_oid_by_names(sp, &refs).ok().flatten()
        })
        .and_then(|o| cat.ts_config_name(o));
    let Some((nsp, cfgname)) = cfg else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid value for parameter \"%s\": \"%s\"", "default_text_search_config", v
        ));
    };
    let nspname = cat.namespace(nsp).map_or("", |n| n.nspname.as_str());
    Ok(Some(format!(
        "{}.{}",
        guc::quote_identifier(nspname, false),
        guc::quote_identifier(cfgname, false)
    )))
}

/// The context `set_config_option` runs `name` in for `role`: a SUSET
/// parameter is open to a non-superuser (`context` = `Userset`) holding
/// `GRANT SET ON PARAMETER` on exactly that parameter (`pg_parameter_aclcheck`
/// in guc.c `set_config_with_handle`).
pub fn grant_context(
    g: &Guc,
    cat: &CatalogSnapshot,
    role: storage::Oid,
    name: &str,
    context: Context,
) -> Context {
    if context == Context::Userset
        && g.def_of(name).is_some_and(|d| d.context == Context::Suset)
        && cat.parameter_aclcheck(role, &guc::name_for_parameter_acl(name), catalog::ACL_SET)
    {
        Context::Suset
    } else {
        context
    }
}

/// `ProcessGUCArray` with `GUC_ACTION_SAVE` for a function's `SET` items
/// (`name=value`), at the caller's new nest level.
pub fn set_function_items(
    g: &mut guc::Guc,
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    items: &[String],
    context: Context,
    role: storage::Oid,
) -> Result<()> {
    for it in items {
        let (n, v) = it.split_once('=').unwrap_or((it, ""));
        let canon = check_ts_config_setting(cat, sp, n, v)?;
        g.set(
            n,
            canon.as_deref().or(Some(v)),
            grant_context(g, cat, role, n, context),
            Source::Session,
            Action::Save,
        )?;
    }
    Ok(())
}

/// The catalog part of `check_default_table_access_method` (tableamapi.c,
/// with `get_table_am_oid(missing_ok)`); the empty and too-long checks
/// are the GUC crate's hook.
pub fn check_table_am_setting(cat: &CatalogSnapshot, name: &str, v: &str) -> Result<()> {
    if !name.eq_ignore_ascii_case("default_table_access_method") || v.is_empty() || v.len() >= 64 {
        return Ok(());
    }
    match cat.am_by_name(v) {
        Some(am) if am.amtype != b't' => Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "access method \"%s\" is not of type %s", &am.amname, "TABLE"
        )),
        Some(_) => Ok(()),
        None => Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid value for parameter \"%s\": \"%s\"", "default_table_access_method", v
        )
        .detail(
            "Table access method \"%s\" does not exist.",
            errors::args![v],
        )),
    }
}

/// `check_default_tablespace` and `check_temp_tablespaces`
/// (tablespace.c) for an interactive SET: the tablespaces must exist
/// (temp_tablespaces: and `role` may create in them).
pub fn check_tablespace_setting(
    cat: &CatalogSnapshot,
    x: &storage::Transaction,
    role: u32,
    name: &str,
    v: &str,
) -> Result<()> {
    if name.eq_ignore_ascii_case("default_tablespace") {
        if !v.is_empty() && cat.tablespace_by_name(x, v)?.is_none() {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid value for parameter \"%s\": \"%s\"", "default_tablespace", v
            )
            .detail("Tablespace \"%s\" does not exist.", errors::args![v]));
        }
    } else if name.eq_ignore_ascii_case("temp_tablespaces") {
        for n in guc::split_identifier_string(v, b',', cat.encoding()).unwrap_or_default() {
            if n.is_empty() {
                continue;
            }
            let Some(t) = cat.tablespace_by_name(x, &n)? else {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "tablespace \"%s\" does not exist", &n
                ));
            };
            if t.oid != cat.db.tablespace && !cat.tablespace_create_ok(&t, role) {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied for tablespace %s", &n
                ));
            }
        }
    }
    Ok(())
}

/// `check_role` and `check_session_authorization` (commands/variable.c):
/// whether the session may set `role` / `session_authorization` to `v`.
/// `auth`: the authenticated role; `session_user`: the current
/// `session_authorization`.
pub fn check_role_setting(
    cat: &CatalogSnapshot,
    auth: storage::Oid,
    session_user: &str,
    name: &str,
    v: &str,
) -> Result<()> {
    let is_role = name.eq_ignore_ascii_case("role");
    if !(is_role && v != "none" || name.eq_ignore_ascii_case("session_authorization")) {
        return Ok(());
    }
    let Some(r) = cat.authid_by_name(v) else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "role \"%s\" does not exist", v
        ));
    };
    if is_role {
        let session = cat.authid_by_name(session_user).map_or(0, |a| a.oid);
        if !cat.member_can_set_role(session, r.oid) {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to set role \"%s\"", v
            ));
        }
    } else if r.oid != auth && !cat.is_superuser(auth) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to set session authorization \"%s\"", v
        ));
    }
    Ok(())
}

/// `ExecSetVariableStmt` for procedural code. `snap`: a snapshot was
/// taken in this transaction. SET ROLE and SESSION AUTHORIZATION only change
/// the settings; the caller's `Spi` picks up the new user.
pub fn set(ctx: &QueryCtx, s: &VariableSetStmt, snap: bool) -> Result<()> {
    let action = if s.is_local {
        Action::Local
    } else {
        Action::Set
    };
    let name = s.name.as_deref().unwrap_or("");
    let sub = ctx.xact.nest_level() > 0;
    let value = |name: &str, v: Option<&str>, action: Action| -> Result<()> {
        let mut g = ctx.guc.guc();
        if name.eq_ignore_ascii_case("role") || name.eq_ignore_ascii_case("session_authorization") {
            // the check hooks of role and session_authorization; Spi
            // follows the new setting (refresh_settings)
            ctx.session.check_sec_rest(name)?;
            let session = g.str("session_authorization").to_string();
            let auth = ctx.session.auth_role.get();
            if let Some(v) = v {
                check_role_setting(ctx.catalog, auth, &session, name, v)?;
            }
            // the assign hooks set is_superuser before the variable itself
            // is reported
            let target = match v {
                Some(v) if v != "none" || name.eq_ignore_ascii_case("session_authorization") => {
                    v.to_string()
                }
                _ if name.eq_ignore_ascii_case("role") => session,
                _ => ctx
                    .catalog
                    .authid(auth)
                    .map_or(String::new(), |a| a.rolname.clone()),
            };
            if let Some(a) = ctx.catalog.authid_by_name(&target) {
                let su = if a.rolsuper { "on" } else { "off" };
                let _ = g.set(
                    "is_superuser",
                    Some(su),
                    Context::Internal,
                    Source::DynamicDefault,
                    Action::Set,
                );
            }
            let c = if ctx.superuser {
                Context::Suset
            } else {
                Context::Userset
            };
            return g.set(name, v, c, Source::Session, action).map(|_| ());
        }
        let canon = match v {
            Some(v) => {
                check_transaction_setting(&g, sub, snap, name, v)?;
                check_table_am_setting(ctx.catalog, name, v)?;
                check_tablespace_setting(ctx.catalog, ctx.xact, ctx.role, name, v)?;
                check_ts_config_setting(ctx.catalog, ctx.search_path, name, v)?
            }
            None => None,
        };
        let c = if ctx.superuser {
            Context::Suset
        } else {
            grant_context(&g, ctx.catalog, ctx.role, name, Context::Userset)
        };
        g.set(name, canon.as_deref().or(v), c, Source::Session, action)
            .map(|_| ())
    };
    let var = |name: &str, args: &[&Node], action: Action| -> Result<()> {
        let args = args
            .iter()
            .map(|a| set_arg(a))
            .collect::<Result<Vec<_>>>()?;
        let v = ctx.guc.guc().flatten_set_args(name, &args)?;
        value(name, v.as_deref(), action)
    };
    match s.kind {
        V::Value => var(name, &s.args.iter().collect::<Vec<_>>(), action),
        V::Current => {
            let v = ctx.guc.guc().show(name)?.1;
            value(name, Some(&v), action)
        }
        V::Multi if name == "TRANSACTION SNAPSHOT" => Err(not_implemented()),
        V::Multi => {
            // TRANSACTION sets transaction_*, SESSION CHARACTERISTICS
            // the default_transaction_* ones.
            let prefix = if name == "TRANSACTION" {
                ""
            } else {
                "default_"
            };
            for a in &s.args {
                if let Node::DefElem(d) = a {
                    var(
                        &format!("{prefix}{}", d.defname),
                        &d.arg.iter().collect::<Vec<_>>(),
                        action,
                    )?;
                }
            }
            Ok(())
        }
        V::Default | V::Reset => value(name, None, action),
        V::ResetAll => {
            ctx.guc.guc().reset_all();
            Ok(())
        }
    }
}

/// SHOW: the column names and the rows (one, or all settings).
pub fn show(ctx: &QueryCtx, name: &str) -> Result<(Vec<String>, Vec<Vec<String>>)> {
    let mut g = ctx.guc.guc();
    let read_all = read_all_settings(ctx.catalog, ctx.role);
    if name.eq_ignore_ascii_case("all") {
        let rows = g
            .show_all(read_all)
            .into_iter()
            .map(|(n, v, d)| vec![n.into(), v, d.into()])
            .collect();
        return Ok((
            vec!["name".into(), "setting".into(), "description".into()],
            rows,
        ));
    }
    g.check_visible(name, read_all)?;
    let (col, v) = g.show(name)?;
    Ok((vec![col], vec![vec![v]]))
}

/// `has_privs_of_role(role, ROLE_PG_READ_ALL_SETTINGS)`: may see
/// GUC_SUPERUSER_ONLY settings (guc_funcs.c `ConfigOptionIsVisible`).
pub fn read_all_settings(cat: &catalog::CatalogSnapshot, role: storage::Oid) -> bool {
    cat.has_privs_of_role(role, catalog::ROLE_PG_READ_ALL_SETTINGS)
}
