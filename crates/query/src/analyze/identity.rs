//! Identity columns in INSERT and UPDATE: the OVERRIDING rules of
//! rewriteHandler.c `rewriteTargetListIU`, and `build_column_default`'s
//! `NextValueExpr`.
//!
//! A DEFAULT in the statement has already become the column's
//! `NextValueExpr` by the time these checks run, so a `NextValue`
//! expression means "DEFAULT was written".
//!
//! Not here: the unused columns of a multi-row VALUES get NULLs only for
//! OVERRIDING USER VALUE (stock also does it when every row says DEFAULT,
//! which here still draws the sequence values).

use super::null_const;
use crate::nodes::{Expr, Query, RteKind};
use catalog::PgAttribute;
use errors::{PgError, Result, error, sqlstate};
use parser::ast::OverridingKind;

fn default_written(q: &Query, e: &Expr) -> bool {
    match e {
        Expr::NextValue(_) => true,
        Expr::Var(v) => match q.rtable.get(v.varno.wrapping_sub(1)).map(|r| &r.kind) {
            Some(RteKind::Values { lists, .. }) => lists
                .iter()
                .all(|l| matches!(l.get(v.varattno as usize - 1), Some(Expr::NextValue(_)))),
            _ => false,
        },
        _ => false,
    }
}

/// `NextValueExpr` for identity column `a`.
pub(crate) fn next_value(cat: &catalog::CatalogSnapshot, a: &PgAttribute) -> Result<Expr> {
    let seqid = cat.identity_sequence(a.attrelid, a.attnum).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "no identity sequence found for column \"%s\"", &a.attname
        )
    })?;
    Ok(Expr::NextValue(crate::nodes::NextValueExpr {
        seqid,
        type_id: a.atttypid,
    }))
}

fn generated_error(a: &PgAttribute) -> PgError {
    error!(
        sqlstate::GENERATED_ALWAYS,
        "cannot insert a non-DEFAULT value into column \"%s\"", &a.attname
    )
    .detail(
        "Column \"%s\" is a generated column.",
        errors::args![a.attname.clone()],
    )
}

fn always_error(a: &PgAttribute) -> PgError {
    error!(
        sqlstate::GENERATED_ALWAYS,
        "cannot insert a non-DEFAULT value into column \"%s\"", &a.attname
    )
    .detail(
        "Column \"%s\" is an identity column defined as GENERATED ALWAYS.",
        errors::args![a.attname.clone()],
    )
    .hint("Use OVERRIDING SYSTEM VALUE to override.", vec![])
}

/// The identity part of `rewriteTargetListIU` for an INSERT whose target
/// list `q.target_list` has the explicitly assigned columns.
pub(crate) fn apply_insert(
    cat: &catalog::CatalogSnapshot,
    q: &mut Query,
    attrs: &[PgAttribute],
    ov: OverridingKind,
) -> Result<()> {
    // Only DEFAULT can be inserted into a generated column; its value
    // is NULL here (computed later, or never for VIRTUAL).
    for a in attrs
        .iter()
        .filter(|a| !a.attisdropped && a.attgenerated != 0)
    {
        let Some(i) = q.target_list.iter().position(|t| t.resno == a.attnum) else {
            continue;
        };
        if !default_written(q, &q.target_list[i].expr) {
            return Err(generated_error(a));
        }
        if let Expr::Var(v) = &q.target_list[i].expr
            && let Some(RteKind::Values { lists, .. }) =
                q.rtable.get_mut(v.varno - 1).map(|r| &mut r.kind)
        {
            let col = v.varattno as usize - 1;
            for l in lists {
                l[col] = null_const(a.atttypid);
            }
        }
        q.target_list[i].expr = null_const(a.atttypid);
    }
    for a in attrs
        .iter()
        .filter(|a| !a.attisdropped && a.attidentity != 0)
    {
        let Some(i) = q.target_list.iter().position(|t| t.resno == a.attnum) else {
            continue; // not given: the default fills it in
        };
        let mut apply = default_written(q, &q.target_list[i].expr);
        if a.attidentity == b'a' && !apply {
            match ov {
                OverridingKind::UserValue => apply = true,
                OverridingKind::SystemValue => {}
                OverridingKind::NotSet => return Err(always_error(a)),
            }
        }
        if a.attidentity == b'd' && ov == OverridingKind::UserValue {
            apply = true;
        }
        if !apply {
            continue;
        }
        if let Expr::Var(v) = &q.target_list[i].expr
            && let Some(RteKind::Values { lists, .. }) =
                q.rtable.get_mut(v.varno - 1).map(|r| &mut r.kind)
        {
            let col = v.varattno as usize - 1;
            for l in lists {
                if let Expr::NextValue(n) = &l[col] {
                    l[col] = null_const(n.type_id);
                }
            }
        }
        q.target_list[i].expr = next_value(cat, a)?;
    }
    Ok(())
}

/// UPDATE: an identity ALWAYS column can only be set to DEFAULT.
pub(crate) fn check_update(a: &PgAttribute, e: &Expr) -> Result<()> {
    if a.attidentity == b'a' && !matches!(e, Expr::NextValue(_)) {
        return Err(error!(
            sqlstate::GENERATED_ALWAYS,
            "column \"%s\" can only be updated to DEFAULT", &a.attname
        )
        .detail(
            "Column \"%s\" is an identity column defined as GENERATED ALWAYS.",
            errors::args![a.attname.clone()],
        ));
    }
    Ok(())
}

/// An assignment to a column of an updatable view's base table: the
/// identity rules of `rewriteTargetListIU` applied to the value `e`.
pub(crate) fn assigned(
    cat: &catalog::CatalogSnapshot,
    a: &PgAttribute,
    insert: bool,
    ov: OverridingKind,
    e: Expr,
) -> Result<Expr> {
    if a.attgenerated != 0 {
        if matches!(e, Expr::NextValue(_)) {
            return Ok(null_const(a.atttypid));
        }
        return Err(if insert {
            generated_error(a)
        } else {
            error!(
                sqlstate::GENERATED_ALWAYS,
                "column \"%s\" can only be updated to DEFAULT", &a.attname
            )
            .detail(
                "Column \"%s\" is a generated column.",
                errors::args![a.attname.clone()],
            )
        });
    }
    if a.attidentity == 0 {
        return Ok(e);
    }
    if !insert {
        check_update(a, &e)?;
        return Ok(e);
    }
    let mut apply = matches!(e, Expr::NextValue(_));
    if a.attidentity == b'a' && !apply {
        match ov {
            OverridingKind::UserValue => apply = true,
            OverridingKind::SystemValue => {}
            OverridingKind::NotSet => return Err(always_error(a)),
        }
    }
    if a.attidentity == b'd' && ov == OverridingKind::UserValue {
        apply = true;
    }
    if apply { next_value(cat, a) } else { Ok(e) }
}
