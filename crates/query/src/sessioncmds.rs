//! DISCARD (matches src/backend/commands/discard.c; the GUC and protocol
//! side of DISCARD ALL is in the server), LISTEN / UNLISTEN / NOTIFY (async.c
//! checks only: there are no other sessions to deliver to yet).

use crate::QueryCtx;
use crate::utility::UtilityResult;
use errors::{Result, error, sqlstate};
use parser::ast::{DiscardMode, Stmt};

const NAMEDATALEN: usize = 64;
const NOTIFY_PAYLOAD_MAX_LENGTH: usize = 7999;

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Discard(d) => d.target != DiscardMode::Sequences,
        Stmt::Listen(_) | Stmt::Unlisten(_) | Stmt::Notify(_) => true,
        _ => false,
    }
}

fn done(tag: &str, catalog: Option<catalog::CatalogSnapshot>) -> Result<UtilityResult> {
    Ok(UtilityResult {
        tag: tag.into(),
        catalog,
        notices: Vec::new(),
        rows: None,
    })
}

pub fn run(_sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    match stmt {
        // DiscardCommand
        Stmt::Discard(d) => match d.target {
            // ResetPlanCache: SQL functions plan their statements again
            DiscardMode::Plans => {
                ctx.session.sql_fns.take();
                done("DISCARD PLANS", None)
            }
            DiscardMode::Temp => done(
                "DISCARD TEMP",
                crate::tablecmds::remove_temp_relations(ctx)?,
            ),
            _ => {
                // DiscardAll: the rest of it (GUCs, portals) ran in the server.
                ctx.session.prepared.borrow_mut().clear();
                ctx.session.sql_fns.take();
                crate::notify::queue_action(ctx.session, crate::notify::Action::UnlistenAll);
                ctx.session.seqs.take();
                crate::portalcmds::close(&parser::ast::ClosePortalStmt { portalname: None }, ctx)?;
                done("DISCARD ALL", crate::tablecmds::remove_temp_relations(ctx)?)
            }
        },
        Stmt::Listen(l) => {
            crate::notify::queue_action(
                ctx.session,
                crate::notify::Action::Listen(l.conditionname.clone()),
            );
            done("LISTEN", None)
        }
        Stmt::Unlisten(u) => {
            crate::notify::queue_action(
                ctx.session,
                match &u.conditionname {
                    Some(c) => crate::notify::Action::Unlisten(c.clone()),
                    None => crate::notify::Action::UnlistenAll,
                },
            );
            done("UNLISTEN", None)
        }
        Stmt::Notify(n) => {
            notify(ctx, n)?;
            done("NOTIFY", None)
        }
        _ => unreachable!(),
    }
}

/// `Async_Notify`.
pub(crate) fn notify(ctx: &QueryCtx, n: &parser::ast::NotifyStmt) -> Result<()> {
    let c = n.conditionname.len();
    let p = n.payload.as_ref().map_or(0, |p| p.len());
    if c == 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "channel name cannot be empty"
        ));
    }
    if c >= NAMEDATALEN {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "channel name too long"
        ));
    }
    if p >= NOTIFY_PAYLOAD_MAX_LENGTH {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "payload string too long"
        ));
    }
    crate::notify::queue(
        ctx.session,
        &n.conditionname,
        n.payload.as_deref().unwrap_or(""),
    );
    Ok(())
}
