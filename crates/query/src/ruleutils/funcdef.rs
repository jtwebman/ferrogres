//! `pg_get_functiondef`, `pg_get_function_arguments`,
//! `pg_get_function_identity_arguments`, `pg_get_function_result`,
//! `pg_get_function_arg_default` and `pg_get_function_sqlbody`; matches
//! src/backend/utils/adt/ruleutils.c.

use super::*;
use crate::analyze::format_type_be;
use catalog::PgProc;
use errors::{error, sqlstate};

const INTERNAL_LANGUAGE_ID: Oid = 12;
const C_LANGUAGE_ID: Oid = 13;
const SQL_LANGUAGE_ID: Oid = 14;

/// A function's arguments as `get_func_arg_info` gives them.
fn arg_info(p: &PgProc) -> Vec<(Oid, Option<&str>, u8)> {
    let types = p.proallargtypes.as_ref().unwrap_or(&p.proargtypes);
    types
        .iter()
        .enumerate()
        .map(|(i, &t)| {
            let name = p
                .proargnames
                .as_ref()
                .and_then(|n| n.get(i))
                .map(String::as_str);
            let mode = p.proargmodes.as_ref().map_or(b'i', |m| m[i]);
            (t, name, mode)
        })
        .collect()
}

fn argdefaults(p: &PgProc) -> Result<Vec<Expr>> {
    match &p.proargdefaults {
        Some(s) => crate::nodes::read::string_to_list(s),
        None => Ok(Vec::new()),
    }
}

/// `deparse_expression(expr, NIL, false, false)`.
fn deparse(io: &IoCx, e: &Expr) -> String {
    let pretty = Pretty {
        paren: false,
        indent: false,
        schema: false,
    };
    deparse_expression(io, e, 0, pretty)
}

/// `print_function_arguments`; the number of arguments printed.
fn print_function_arguments(
    io: &IoCx,
    buf: &mut String,
    p: &PgProc,
    print_table_args: bool,
    mut print_defaults: bool,
) -> Result<usize> {
    let (cat, sp) = (io.cat, io.sp);
    let args = arg_info(p);
    let numargs = args.len();
    let mut nlackdefaults = numargs as i64;
    let mut defaults = Vec::new();
    if print_defaults && p.pronargdefaults > 0 {
        defaults = argdefaults(p)?;
        if p.proargdefaults.is_some() {
            nlackdefaults = p.pronargs as i64 - defaults.len() as i64;
        }
    }
    let mut next_default = defaults.iter();
    let mut insertorderbyat: i64 = -1;
    if p.prokind == b'a'
        && let Some(agg) = cat.aggregate(p.oid)
        && matches!(agg.aggkind, b'o' | b'h')
    {
        insertorderbyat = agg.aggnumdirectargs as i64;
    }
    let mut argsprinted = 0usize;
    let mut inputargno = 0i64;
    let mut i = 0usize;
    while i < numargs {
        let (argtype, argname, argmode) = args[i];
        let (modename, isinput) = match argmode {
            b'i' => (if p.prokind == b'p' { "IN " } else { "" }, true),
            b'b' => ("INOUT ", true),
            b'o' => ("OUT ", false),
            b'v' => ("VARIADIC ", true),
            b't' => ("", false),
            m => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "invalid parameter mode '%c'", m as char
                ));
            }
        };
        if isinput {
            inputargno += 1;
        }
        if print_table_args != (argmode == b't') {
            i += 1;
            continue;
        }
        if argsprinted as i64 == insertorderbyat {
            if argsprinted > 0 {
                buf.push(' ');
            }
            buf.push_str("ORDER BY ");
        } else if argsprinted > 0 {
            buf.push_str(", ");
        }
        buf.push_str(modename);
        if let Some(n) = argname.filter(|n| !n.is_empty()) {
            let _ = write!(buf, "{} ", quote(n));
        }
        buf.push_str(&format_type_be(cat, sp, argtype));
        if print_defaults
            && isinput
            && inputargno > nlackdefaults
            && let Some(e) = next_default.next()
        {
            let _ = write!(buf, " DEFAULT {}", deparse(io, e));
        }
        argsprinted += 1;
        // the last argument of an ordered-set aggregate that is also the
        // first of its aggregated ones: print it again
        if argsprinted as i64 == insertorderbyat && i == numargs - 1 {
            print_defaults = false;
            continue;
        }
        i += 1;
    }
    Ok(argsprinted)
}

/// `print_function_rettype`.
fn print_function_rettype(io: &IoCx, buf: &mut String, p: &PgProc) -> Result<()> {
    let mut rbuf = String::new();
    let mut ntabargs = 0;
    if p.proretset {
        rbuf.push_str("TABLE(");
        ntabargs = print_function_arguments(io, &mut rbuf, p, true, false)?;
        if ntabargs > 0 {
            rbuf.push(')');
        } else {
            rbuf.clear();
        }
    }
    if ntabargs == 0 {
        if p.proretset {
            rbuf.push_str("SETOF ");
        }
        rbuf.push_str(&format_type_be(io.cat, io.sp, p.prorettype));
    }
    buf.push_str(&rbuf);
    Ok(())
}

/// The `SET` items of function `oid` (`proconfig`), which the catalog
/// snapshot doesn't hold.
// ponytail: reads pg_proc whole, sees only committed rows.
fn proconfig(io: &IoCx, oid: Oid) -> Result<Vec<String>> {
    let Some(env) = io.env else {
        return Ok(Vec::new());
    };
    let (cat, c) = (io.cat, env.xact.cluster());
    let desc = cat.tuple_desc(1255);
    let Some(i) = desc.iter().position(|a| a.name == "proconfig") else {
        return Ok(Vec::new());
    };
    let text = typeio::elem_info(cat, types::typoid::TEXT)?;
    for t in c.scan(cat.locator(c, 1255)?)? {
        let t = t?;
        let v = t.deform(c, &desc[..=i])?;
        if v[0].as_ref().map(|d| d.as_oid()) != Some(oid) {
            continue;
        }
        let Some(d) = &v[i] else { break };
        let arr = types::array::Array::decode(d.as_bytes(), &text)?;
        return Ok(arr
            .items
            .iter()
            .flatten()
            .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned())
            .collect());
    }
    Ok(Vec::new())
}

/// `print_function_sqlbody`.
fn print_function_sqlbody(io: &IoCx, buf: &mut String, p: &PgProc, body: &str) -> Result<()> {
    let queries = crate::nodes::read::string_to_body(body)?;
    // input arguments' names (`get_func_input_arg_names`)
    let argnames: Vec<Option<String>> = arg_info(p)
        .into_iter()
        .filter(|a| matches!(a.2, b'i' | b'b' | b'v'))
        .map(|a| a.1.filter(|n| !n.is_empty()).map(str::to_string))
        .collect();
    let funcargs = Some((p.proname.clone(), argnames));
    if body.starts_with('(') {
        let pretty = Pretty {
            paren: false,
            indent: true,
            schema: false,
        };
        buf.push_str("BEGIN ATOMIC\n");
        for q in &queries {
            let mut d = Dp::new(io, pretty);
            d.funcargs = funcargs.clone();
            d.query_def(q, None, false, 1);
            buf.push_str(&d.buf);
            buf.push_str(";\n");
        }
        buf.push_str("END");
    } else {
        let pretty = Pretty {
            paren: false,
            indent: false,
            schema: false,
        };
        let mut d = Dp::new(io, pretty);
        d.funcargs = funcargs;
        // (the reader drops Query.isReturn)
        if body.contains(":isReturn true") {
            d.buf.push_str("RETURN ");
            d.expr(&queries[0].target_list[0].expr, false);
        } else {
            d.query_def(&queries[0], None, false, 0);
        }
        buf.push_str(&d.buf);
    }
    Ok(())
}

fn lookup<'a>(io: &'a IoCx, a: &[Option<Datum>]) -> Option<&'a PgProc> {
    io.cat.proc(a[0].as_ref()?.as_oid())
}

fn function_arguments(io: &IoCx, a: &[Option<Datum>], defaults: bool) -> Result<Option<Datum>> {
    let Some(p) = lookup(io, a) else {
        return Ok(None);
    };
    let mut buf = String::new();
    print_function_arguments(io, &mut buf, p, false, defaults)?;
    reply(Ok(Some(buf)))
}

pub(super) fn native(prosrc: &str) -> Option<crate::exec::funcs::Native> {
    use crate::exec::funcs::Native::Scalar;
    Some(match prosrc {
        "pg_get_function_arguments" => Scalar(|cx, a| function_arguments(cx.io, a, true)),
        "pg_get_function_identity_arguments" => Scalar(|cx, a| function_arguments(cx.io, a, false)),
        "pg_get_function_result" => Scalar(|cx, a| {
            let Some(p) = lookup(cx.io, a) else {
                return Ok(None);
            };
            if p.prokind == b'p' {
                return Ok(None);
            }
            let mut buf = String::new();
            print_function_rettype(cx.io, &mut buf, p)?;
            reply(Ok(Some(buf)))
        }),
        "pg_get_function_arg_default" => Scalar(|cx, a| {
            let (Some(p), Some(n)) = (lookup(cx.io, a), &a[1]) else {
                return Ok(None);
            };
            let nth_arg = n.as_i32();
            let args = arg_info(p);
            let is_input = |i: usize| matches!(args[i].2, b'i' | b'b' | b'v');
            if nth_arg < 1 || nth_arg as usize > args.len() || !is_input(nth_arg as usize - 1) {
                return Ok(None);
            }
            let nth_inputarg = (0..nth_arg as usize).filter(|&i| is_input(i)).count() as i64;
            if p.proargdefaults.is_none() {
                return Ok(None);
            }
            let defaults = argdefaults(p)?;
            let nth = nth_inputarg - 1 - (p.pronargs as i64 - p.pronargdefaults as i64);
            if nth < 0 || nth as usize >= defaults.len() {
                return Ok(None);
            }
            reply(Ok(Some(deparse(cx.io, &defaults[nth as usize]))))
        }),
        "pg_get_function_sqlbody" => Scalar(|cx, a| {
            let Some(p) = lookup(cx.io, a) else {
                return Ok(None);
            };
            let Some(body) = cx.io.cat.proc_sqlbody(p.oid).flatten() else {
                return Ok(None);
            };
            let mut buf = String::new();
            print_function_sqlbody(cx.io, &mut buf, p, body)?;
            reply(Ok(Some(buf)))
        }),
        "pg_get_functiondef" => Scalar(|cx, a| {
            let Some(p) = lookup(cx.io, a) else {
                return Ok(None);
            };
            reply(get_functiondef(cx.io, p).map(Some))
        }),
        _ => return None,
    })
}

/// `pg_get_functiondef`.
fn get_functiondef(io: &IoCx, p: &PgProc) -> Result<String> {
    let cat = io.cat;
    if p.prokind == b'a' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is an aggregate function",
            p.proname.as_str()
        ));
    }
    let isfunction = p.prokind != b'p';
    let nsp = cat.namespace(p.pronamespace).map_or("???", |n| {
        // get_namespace_name_or_temp
        if n.nspname.starts_with("pg_temp_") {
            "pg_temp"
        } else {
            n.nspname.as_str()
        }
    });
    let mut buf = format!(
        "CREATE OR REPLACE {} {}(",
        if isfunction { "FUNCTION" } else { "PROCEDURE" },
        quote_qualified(Some(nsp), &p.proname)
    );
    print_function_arguments(io, &mut buf, p, false, true)?;
    buf.push_str(")\n");
    if isfunction {
        buf.push_str(" RETURNS ");
        print_function_rettype(io, &mut buf, p)?;
        buf.push('\n');
    }
    // print_function_trftypes
    if let Some(t) = p.protrftypes.as_ref().filter(|t| !t.is_empty()) {
        let v: Vec<String> = (t.iter())
            .map(|&t| format!("FOR TYPE {}", format_type_be(cat, io.sp, t)))
            .collect();
        let _ = writeln!(buf, " TRANSFORM {}", v.join(", "));
    }
    let lang = cat
        .language(p.prolang)
        .map_or("???", |l| l.lanname.as_str());
    let _ = writeln!(buf, " LANGUAGE {}", quote(lang));
    let oldlen = buf.len();
    if p.prokind == b'w' {
        buf.push_str(" WINDOW");
    }
    match p.provolatile {
        b'i' => buf.push_str(" IMMUTABLE"),
        b's' => buf.push_str(" STABLE"),
        _ => {}
    }
    match p.proparallel {
        b's' => buf.push_str(" PARALLEL SAFE"),
        b'r' => buf.push_str(" PARALLEL RESTRICTED"),
        _ => {}
    }
    if p.proisstrict {
        buf.push_str(" STRICT");
    }
    if p.prosecdef {
        buf.push_str(" SECURITY DEFINER");
    }
    if p.proleakproof {
        buf.push_str(" LEAKPROOF");
    }
    let procost = if p.prolang == INTERNAL_LANGUAGE_ID || p.prolang == C_LANGUAGE_ID {
        1.0
    } else {
        100.0
    };
    if p.procost != procost {
        let _ = write!(buf, " COST {}", errors::fmt_g(p.procost as f64, 6));
    }
    if p.prorows > 0.0 && p.prorows != 1000.0 {
        let _ = write!(buf, " ROWS {}", errors::fmt_g(p.prorows as f64, 6));
    }
    if p.prosupport != 0 {
        let d = Dp::new(io, Pretty::flags(false));
        let _ = write!(buf, " SUPPORT {}", d.func_name(p.prosupport));
    }
    if oldlen != buf.len() {
        buf.push('\n');
    }
    for item in proconfig(io, p.oid)? {
        let Some(pos) = item.find('=') else { continue };
        let name = &item[..pos];
        let _ = write!(buf, " SET {} TO ", quote(name));
        let value = &item[pos + 1..];
        let mut d = Dp::new(io, Pretty::flags(false));
        // GUC_LIST_QUOTE (guc_parameters.dat)
        if matches!(
            name.to_ascii_lowercase().as_str(),
            "search_path"
                | "temp_tablespaces"
                | "local_preload_libraries"
                | "session_preload_libraries"
                | "shared_preload_libraries"
                | "oauth_validator_libraries"
                | "output_plugin_libraries"
                | "unix_socket_directories"
        ) {
            let list = guc::split_guc_list(value, b',').ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "invalid list syntax in proconfig item"
                )
            })?;
            if list.is_empty() {
                buf.push_str("NULL");
            }
            for (i, v) in list.iter().enumerate() {
                if i > 0 {
                    buf.push_str(", ");
                }
                d.constant_text(v);
            }
        } else {
            d.constant_text(value);
        }
        buf.push_str(&d.buf);
        buf.push('\n');
    }
    if let Some(body) = cat
        .proc_sqlbody(p.oid)
        .flatten()
        .filter(|_| p.prolang == SQL_LANGUAGE_ID)
    {
        print_function_sqlbody(io, &mut buf, p, body)?;
    } else {
        buf.push_str("AS ");
        let mut d = Dp::new(io, Pretty::flags(false));
        if let Some(bin) = &p.probin {
            d.constant_text(bin);
            d.buf.push_str(", ");
        }
        buf.push_str(&d.buf);
        let mut dq = format!("${}", if isfunction { "function" } else { "procedure" });
        while p.prosrc.contains(&dq) {
            dq.push('x');
        }
        dq.push('$');
        buf.push_str(&dq);
        buf.push_str(&p.prosrc);
        buf.push_str(&dq);
    }
    buf.push('\n');
    Ok(buf)
}
