//! Procedural languages on the extension API ([`ext::lang`]): the
//! [`ProcLanguage`] hooks of a language whose call handler is an
//! extension's [`ext::Function::Language`] symbol (fmgr's
//! `fmgr_info_cxt_security` for `prolang` with a `lanplcallfoid`,
//! `ExecuteDoStmt`'s `laninline`, `CreateFunction`'s `lanvalidator`).

use crate::QueryCtx;
use crate::exec::ExecCx;
use crate::exec::expr::Row;
use crate::funccmds::ExtCx;
use crate::spi::{FnCall, ProcLanguage, Spi, TriggerCall};
use catalog::{CatalogSnapshot, PgLanguage, PgProc};
use errors::{Result, error, sqlstate};
use storage::Oid;

const VOID: Oid = 2278;
const TRIGGER: Oid = 2279;
const EVENT_TRIGGER: Oid = 3838;

/// A language whose handler is on the extension API.
#[derive(Debug)]
pub(crate) struct ExtLanguage {
    lang: Oid,
}

/// The language C function `func` (one of its entry points) belongs to,
/// if it is an extension's [`ext::Function::Language`] symbol.
fn entry(cat: &CatalogSnapshot, func: Oid) -> Option<&'static dyn ext::lang::Language> {
    let p = cat.proc(func)?;
    if p.prolang != catalog::C_LANGUAGE_ID {
        return None;
    }
    match crate::funccmds::ext_function(cat, p.probin.as_deref()?, &p.prosrc)? {
        ext::Function::Language(l) => Some(l),
        _ => None,
    }
}

fn proc(cat: &CatalogSnapshot, funcid: Oid) -> Result<&PgProc> {
    cat.proc(funcid).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for function %u", funcid
        )
    })
}

/// The function as the extension API has it.
pub fn proc_view(cat: &CatalogSnapshot, p: &PgProc) -> ext::lang::Proc {
    use ext::lang::{ArgMode, ProcArg, Volatility};
    let types = p.proallargtypes.as_ref().unwrap_or(&p.proargtypes);
    let modes = p.proargmodes.as_deref().unwrap_or_default();
    let names = p.proargnames.as_deref().unwrap_or_default();
    ext::lang::Proc {
        oid: p.oid,
        name: p.proname.clone(),
        schema: cat
            .namespace(p.pronamespace)
            .map_or_else(String::new, |n| n.nspname.clone()),
        source: p.prosrc.clone(),
        args: (types.iter().enumerate())
            .map(|(i, &typid)| ProcArg {
                name: names.get(i).filter(|n| !n.is_empty()).cloned(),
                typid,
                mode: match modes.get(i) {
                    Some(b'o') => ArgMode::Out,
                    Some(b'b') => ArgMode::InOut,
                    Some(b'v') => ArgMode::Variadic,
                    Some(b't') => ArgMode::Table,
                    _ => ArgMode::In,
                },
            })
            .collect(),
        rettype: p.prorettype,
        retset: p.proretset,
        volatility: match p.provolatile {
            b'i' => Volatility::Immutable,
            b's' => Volatility::Stable,
            _ => Volatility::Volatile,
        },
        strict: p.proisstrict,
        procedure: p.prokind == b'p',
        security_definer: p.prosecdef,
        transforms: p.protrftypes.clone().unwrap_or_default(),
    }
}

impl ExtLanguage {
    /// `l`'s hooks, if its call handler is on the extension API.
    pub(crate) fn of(cat: &CatalogSnapshot, l: &PgLanguage) -> Option<ExtLanguage> {
        entry(cat, l.lanplcallfoid).map(|_| ExtLanguage { lang: l.oid })
    }

    fn language<'c>(&self, cat: &'c CatalogSnapshot) -> Result<&'c PgLanguage> {
        cat.language(self.lang).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for language %u", self.lang
            )
        })
    }

    fn handler(&self, cat: &CatalogSnapshot) -> Result<&'static dyn ext::lang::Language> {
        let l = self.language(cat)?;
        entry(cat, l.lanplcallfoid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for function %u", l.lanplcallfoid
            )
        })
    }
}

/// Run `f` with `ecx`, then roll back the subtransactions it left open.
fn finish<T>(ecx: &ExtCx, r: ext::Result<T>) -> Result<T> {
    let end = ecx.end_subxacts();
    let r = ext::host::host_result(r)?;
    end?;
    Ok(r)
}

// ponytail: bridge while PL/pgSQL moves onto ext::lang (P8-11h); goes with ProcLanguage.
/// Run `f` with the extension API's view of a call from the executor.
pub fn with_call_cx<R>(
    cx: &ExecCx,
    f: &FnCall,
    run: impl FnOnce(&dyn ext::Cx) -> ext::Result<R>,
) -> Result<R> {
    let mut ecx = ExtCx::language(cx, f.funcid, f.argtypes, f.rettype);
    ecx.set_nonatomic(f.nonatomic);
    ecx.set_collation(f.inputcollid);
    let r = run(&ecx);
    finish(&ecx, r)
}

/// Run `f` with the extension API's view of a statement (DO, an event
/// trigger, a validator: `cat` the catalogs to see, `sql` the statement).
pub fn with_statement_cx<R>(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    funcid: Oid,
    sql: Option<&str>,
    run: impl FnOnce(&dyn ext::Cx) -> ext::Result<R>,
) -> Result<R> {
    let spi = Spi::from_ctx(ctx);
    let io = spi.io(cat);
    let mut ecx = ExtCx::statement(ctx, &io, funcid);
    if let Some(sql) = sql {
        ecx.set_sql(sql);
    }
    ecx.set_nonatomic(ctx.session.nonatomic.get());
    let r = run(&ecx);
    finish(&ecx, r)
}

impl ProcLanguage for ExtLanguage {
    fn call(&self, cx: &ExecCx, f: &FnCall, args: Row, set: bool) -> Result<(Vec<Row>, bool)> {
        let cat = cx.io.cat;
        let p = proc(cat, f.funcid)?;
        let lang = self.handler(cat)?;
        let view = proc_view(cat, p);
        let mut ecx = ExtCx::language(cx, f.funcid, f.argtypes, f.rettype);
        ecx.set_nonatomic(f.nonatomic);
        let r = lang.call(&ecx, &view, &ext::host::opt_datums(&args));
        let r = finish(&ecx, r)?;
        if view.rettype == VOID && !view.procedure {
            // a void function's result is a non-null void (pl_exec.c, plpy_exec.c)
            return Ok((vec![vec![Some(types::Datum::ByVal(0))]], false));
        }
        Ok(match r {
            ext::lang::Return::Value(v) => (vec![vec![v.map(ext::host::host_datum)]], false),
            ext::lang::Return::Row(r) => (vec![ext::host::host_opt_datums(r)], true),
            ext::lang::Return::Set(rows) => {
                let tuples = crate::exec::sqlfunc::result_columns(cat, p, f.rettype).is_some();
                let mut out = Vec::new();
                for r in rows {
                    out.push(ext::host::host_opt_datums(ext::host::host_result(r)?));
                    if !set {
                        break;
                    }
                }
                (out, tuples)
            }
        })
    }

    fn validate(
        &self,
        ctx: &QueryCtx,
        cat: &CatalogSnapshot,
        sql: &str,
        funcid: Oid,
    ) -> Result<()> {
        let l = self.language(cat)?;
        let Some(v) = (l.lanvalidator != 0)
            .then(|| entry(cat, l.lanvalidator))
            .flatten()
        else {
            return Ok(());
        };
        let view = proc_view(cat, proc(cat, funcid)?);
        let spi = Spi::from_ctx(ctx);
        let io = spi.io(cat);
        let mut ecx = ExtCx::statement(ctx, &io, funcid);
        ecx.set_sql(sql);
        let r = v.validate(&ecx, &view);
        finish(&ecx, r)
    }

    fn inline(&self, ctx: &QueryCtx, sql: &str, source: &str) -> Result<()> {
        let cat = ctx.catalog;
        let l = self.language(cat)?;
        let lang = entry(cat, l.laninline).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for function %u", l.laninline
            )
        })?;
        let spi = Spi::from_ctx(ctx);
        let io = spi.io(cat);
        let mut ecx = ExtCx::statement(ctx, &io, 0);
        ecx.set_sql(sql);
        ecx.set_nonatomic(ctx.session.nonatomic.get());
        let r = lang.inline(&ecx, source);
        finish(&ecx, r)
    }

    fn call_trigger(&self, cx: &ExecCx, t: &TriggerCall) -> Result<Option<Row>> {
        let cat = cx.io.cat;
        let funcid = t.trigger.tgfoid;
        let view = proc_view(cat, proc(cat, funcid)?);
        let lang = self.handler(cat)?;
        let columns: Vec<ext::Column> = (t.cols.iter())
            .map(|c| ext::Column {
                name: c.name.clone(),
                typid: c.typ,
                typmod: c.typmod,
            })
            .collect();
        let schema = cat
            .namespace(t.rel.relnamespace)
            .map_or("", |n| n.nspname.as_str());
        let data = ext::TriggerData {
            name: &t.trigger.tgname,
            args: t.args,
            event: t.event,
            relname: &t.rel.relname,
            relid: t.rel.oid,
            rowtype: t.rel.reltype,
            schema,
            columns: &columns,
            old: t.old.as_deref().map(ext::host::opt_datums),
            new: t.new.as_deref().map(ext::host::opt_datums),
            old_table: t.trigger.tgoldtable.as_deref(),
            new_table: t.trigger.tgnewtable.as_deref(),
        };
        let ecx = ExtCx::language(cx, funcid, &[], TRIGGER);
        let r = lang.trigger(&ecx, &view, &data);
        Ok(finish(&ecx, r)?.map(ext::host::host_opt_datums))
    }

    fn call_event_trigger(
        &self,
        ctx: &QueryCtx,
        funcid: Oid,
        event: &str,
        tag: &str,
    ) -> Result<()> {
        let spi = Spi::from_ctx(ctx);
        let cat = spi.catalog()?;
        let view = proc_view(&cat, proc(&cat, funcid)?);
        let lang = self.handler(&cat)?;
        let io = spi.io(&cat);
        let mut ecx = ExtCx::statement(ctx, &io, funcid);
        ecx.set_rettype(EVENT_TRIGGER);
        let data = ext::lang::EventTriggerData { event, tag };
        let r = lang.event_trigger(&ecx, &view, &data);
        finish(&ecx, r)
    }
}
