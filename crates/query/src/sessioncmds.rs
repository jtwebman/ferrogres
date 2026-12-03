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
            DiscardMode::Plans => done("DISCARD PLANS", None),
            DiscardMode::Temp => done(
                "DISCARD TEMP",
                crate::tablecmds::remove_temp_relations(ctx)?,
            ),
            _ => {
                // DiscardAll: the rest of it (GUCs, portals) ran in the server.
                ctx.session.prepared.borrow_mut().clear();
                ctx.session.listen.borrow_mut().clear();
                if let Some(h) = &ctx.session.hub {
                    h.unlisten(ctx.session.backend_pid, None);
                }
                ctx.session.seqs.take();
                crate::portalcmds::close(&parser::ast::ClosePortalStmt { portalname: None }, ctx)?;
                done("DISCARD ALL", crate::tablecmds::remove_temp_relations(ctx)?)
            }
        },
        Stmt::Listen(l) => {
            ctx.session
                .listen
                .borrow_mut()
                .insert(l.conditionname.clone());
            if let Some(h) = &ctx.session.hub {
                h.listen(
                    ctx.session.backend_pid,
                    ctx.catalog.db.oid,
                    &l.conditionname,
                );
            }
            done("LISTEN", None)
        }
        Stmt::Unlisten(u) => {
            match &u.conditionname {
                Some(c) => {
                    ctx.session.listen.borrow_mut().remove(c);
                }
                None => ctx.session.listen.borrow_mut().clear(),
            }
            if let Some(h) = &ctx.session.hub {
                h.unlisten(ctx.session.backend_pid, u.conditionname.as_deref());
            }
            done("UNLISTEN", None)
        }
        Stmt::Notify(n) => {
            // Async_Notify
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
            done("NOTIFY", None)
        }
        _ => unreachable!(),
    }
}
