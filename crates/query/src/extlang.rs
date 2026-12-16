//! Procedural languages ([`ext::lang`]): the entry points of a language
//! whose call handler is an extension's [`ext::Function::Language`]
//! symbol, PL/pgSQL's included (fmgr's
//! `fmgr_info_cxt_security` for `prolang` with a `lanplcallfoid`,
//! `ExecuteDoStmt`'s `laninline`, `CreateFunction`'s `lanvalidator`).

use crate::QueryCtx;
use crate::exec::ExecCx;
use crate::exec::expr::Row;
use crate::exec::sqlfunc::SqlFnCall;
use crate::funccmds::ExtCx;
use crate::spi::Spi;
use catalog::{CatalogSnapshot, PgLanguage, PgProc};
use errors::{Result, error, sqlstate};
use storage::Oid;

const VOID: Oid = 2278;
const RECORD: Oid = 2249;
const TRIGGER: Oid = 2279;
const EVENT_TRIGGER: Oid = 3838;

/// A language whose handler is on the extension API.
pub(crate) struct ExtLanguage {
    lang: Oid,
    /// Its call handler.
    handler: &'static dyn ext::lang::Language,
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
pub(crate) fn proc_view(cat: &CatalogSnapshot, p: &PgProc) -> ext::lang::Proc {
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
        entry(cat, l.lanplcallfoid).map(|handler| ExtLanguage {
            lang: l.oid,
            handler,
        })
    }

    fn language<'c>(&self, cat: &'c CatalogSnapshot) -> Result<&'c PgLanguage> {
        cat.language(self.lang).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for language %u", self.lang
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

impl ExtLanguage {
    /// Call function `f` with `args` (evaluated, in parameter order). The
    /// rows (one row of one value for a scalar result; all rows for a set
    /// unless `!set`, when the first will do) and whether they are whole
    /// rows of a composite result.
    pub(crate) fn call(
        &self,
        cx: &ExecCx,
        f: &SqlFnCall,
        args: Row,
        set: bool,
    ) -> Result<(Vec<Row>, bool)> {
        let cat = cx.io.cat;
        let p = proc(cat, f.funcid)?;
        let view = proc_view(cat, p);
        let mut ecx = ExtCx::language(cx, f.funcid, &f.argtypes, f.rettype);
        ecx.set_nonatomic(f.nonatomic);
        ecx.set_collation(f.inputcollid);
        ecx.set_coldefs(&f.coldefs);
        let r = self
            .handler
            .call(&ecx, &view, &ext::host::opt_datums(&args));
        let r = finish(&ecx, r)?;
        if view.rettype == VOID && !view.procedure {
            // a void function's result is a non-null void (pl_exec.c, plpy_exec.c)
            return Ok((vec![vec![Some(types::Datum::ByVal(0))]], false));
        }
        Ok(match r {
            ext::lang::Return::Value(v) => (vec![vec![v.map(ext::host::host_datum)]], false),
            ext::lang::Return::Row(r) => (vec![ext::host::host_opt_datums(r)], true),
            ext::lang::Return::Set(rows) => {
                let rt = cat.base_type(f.rettype);
                let tuples =
                    rt == RECORD || crate::exec::sqlfunc::result_columns(cat, p, rt).is_some();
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

    /// CREATE FUNCTION's validator: function `funcid` in `cat` (the
    /// catalogs with the new row), created by statement `sql`.
    pub(crate) fn validate(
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

    /// DO: run `source`, the code block of statement `sql`.
    pub(crate) fn inline(&self, ctx: &QueryCtx, sql: &str, source: &str) -> Result<()> {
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

    /// Call trigger function `funcid` (`ExecCallTriggerFunc`): the row it
    /// returned (in `t.columns` order), `None` for NULL.
    pub(crate) fn trigger(
        &self,
        cx: &ExecCx,
        funcid: Oid,
        t: &ext::TriggerData,
    ) -> Result<Option<Row>> {
        let cat = cx.io.cat;
        let view = proc_view(cat, proc(cat, funcid)?);
        let ecx = ExtCx::language(cx, funcid, &[], TRIGGER);
        let r = self.handler.trigger(&ecx, &view, t);
        Ok(finish(&ecx, r)?.map(ext::host::host_opt_datums))
    }

    /// Call event trigger function `funcid` (`EventTriggerInvoke`) for
    /// `event` (`TG_EVENT`) and command `tag` (`TG_TAG`).
    pub(crate) fn event_trigger(
        &self,
        ctx: &QueryCtx,
        funcid: Oid,
        event: &str,
        tag: &str,
    ) -> Result<()> {
        // fmgr_security_definer: a SECURITY DEFINER function runs as its owner
        let definer = ctx.catalog.proc(funcid).filter(|p| p.prosecdef);
        let dctx;
        let ctx = match definer {
            Some(p) => {
                dctx = QueryCtx {
                    role: p.proowner,
                    superuser: ctx.catalog.is_superuser(p.proowner),
                    ..*ctx
                };
                &dctx
            }
            None => ctx,
        };
        let n = &ctx.session.local_userid_change;
        let bump = definer.is_some() as u32;
        n.set(n.get() + bump);
        let spi = Spi::from_ctx(ctx);
        let r = (|| {
            let cat = spi.catalog()?;
            let view = proc_view(&cat, proc(&cat, funcid)?);
            let io = spi.io(&cat);
            let mut ecx = ExtCx::statement(ctx, &io, funcid);
            ecx.set_rettype(EVENT_TRIGGER);
            let data = ext::lang::EventTriggerData { event, tag };
            let r = self.handler.event_trigger(&ecx, &view, &data);
            finish(&ecx, r)
        })();
        n.set(n.get() - bump);
        r
    }
}
