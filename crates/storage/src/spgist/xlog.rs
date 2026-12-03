//! SP-GiST replay (src/backend/access/spgist/spgxlog.c `spg_redo`) and
//! the record types (spgxlog.h). Record structs are read at their C
//! offsets (padding included).

use super::*;
use crate::xlogreader::Rec;
use crate::xlogrecovery::Redo;

pub(crate) const XLOG_SPGIST_ADD_LEAF: u8 = 0x10;
pub(crate) const XLOG_SPGIST_MOVE_LEAFS: u8 = 0x20;
pub(crate) const XLOG_SPGIST_ADD_NODE: u8 = 0x30;
pub(crate) const XLOG_SPGIST_SPLIT_TUPLE: u8 = 0x40;
pub(crate) const XLOG_SPGIST_PICKSPLIT: u8 = 0x50;
pub(crate) const XLOG_SPGIST_VACUUM_LEAF: u8 = 0x60;
pub(crate) const XLOG_SPGIST_VACUUM_ROOT: u8 = 0x70;
pub(crate) const XLOG_SPGIST_VACUUM_REDIRECT: u8 = 0x80;

fn blkno(r: &Rec, id: u8) -> u32 {
    r.block(id).map_or(INVALID_BLOCK, |b| b.blk)
}

fn offs(d: &[u8], at: usize, n: usize) -> Vec<u16> {
    (0..n).map(|i| u16_at(d, at + 2 * i)).collect()
}

/// `spgxlogState` at `at`: (redirectXid, isBuild).
fn state(d: &[u8], at: usize) -> (u32, bool) {
    (u32_at(d, at), d[at + 4] != 0)
}

/// `addOrReplaceTuple`.
fn add_or_replace(p: &mut [u8], t: &[u8], off: u16) -> Result<()> {
    if off <= page::max_offset(p) {
        if tupstate(item(p, off)) != PLACEHOLDER {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "SPGiST tuple to be replaced is not a placeholder"
            ));
        }
        set_n_placeholder(p, n_placeholder(p) - 1);
        delete_item(p, off);
    }
    if !nbtree::add_item(p, t, t.len(), off) {
        return Err(add_failed(t.len()));
    }
    Ok(())
}

fn link_parent(p: &mut [u8], off: u16, node: u16, link: Tid) -> Result<()> {
    update_node_link(item_mut(p, off), node as usize, link)
}

fn leaf_len(d: &[u8]) -> usize {
    leaf_size(d)
}

fn add_leaf(redo: &mut Redo, r: &Rec) -> Result<()> {
    let d = &r.main;
    let (new_page, nulls) = (d[0] != 0, d[1] != 0);
    let (off_leaf, off_head, off_parent, node_i) =
        (u16_at(d, 2), u16_at(d, 4), u16_at(d, 6), u16_at(d, 8));
    let leaf = &d[10..];
    let leaf = &leaf[..leaf_len(leaf)];
    if let Some(p) = redo.page(r, 0)? {
        if new_page {
            init_page(
                &mut p[..],
                SPGIST_LEAF | if nulls { SPGIST_NULLS } else { 0 },
            );
        }
        if off_leaf != off_head {
            add_or_replace(&mut p[..], leaf, off_leaf)?;
            if off_head != 0 {
                set_leaf_next(item_mut(&mut p[..], off_head), off_leaf);
            }
        } else {
            replace_item(&mut p[..], off_leaf, leaf)?;
        }
    }
    if off_parent != 0 {
        let leaf_blk = blkno(r, 0);
        if let Some(p) = redo.page(r, 1)? {
            link_parent(&mut p[..], off_parent, node_i, (leaf_blk, off_leaf))?;
        }
    }
    Ok(())
}

fn move_leafs(redo: &mut Redo, r: &Rec) -> Result<()> {
    let d = &r.main;
    let n_moves = u16_at(d, 0) as usize;
    let (new_page, replace_dead, nulls) = (d[2] != 0, d[3] != 0, d[4] != 0);
    let (off_parent, node_i) = (u16_at(d, 6), u16_at(d, 8));
    let (xid, is_build) = state(d, 12);
    let n_insert = if replace_dead { 1 } else { n_moves + 1 };
    let to_delete = offs(d, 20, n_moves);
    let to_insert = offs(d, 20 + 2 * n_moves, n_insert);
    let mut at = 20 + 2 * (n_moves + n_insert);
    let dst = blkno(r, 1);
    if let Some(p) = redo.page(r, 1)? {
        if new_page {
            init_page(
                &mut p[..],
                SPGIST_LEAF | if nulls { SPGIST_NULLS } else { 0 },
            );
        }
        for &off in &to_insert {
            let n = leaf_len(&d[at..]);
            add_or_replace(&mut p[..], &d[at..at + n], off)?;
            at += n;
        }
    }
    let last = *to_insert.last().unwrap();
    if let Some(p) = redo.page(r, 0)? {
        let first = if is_build { PLACEHOLDER } else { REDIRECT };
        multi_delete(&mut p[..], &to_delete, first, PLACEHOLDER, (dst, last), xid)?;
    }
    if let Some(p) = redo.page(r, 2)? {
        link_parent(&mut p[..], off_parent, node_i, (dst, last))?;
    }
    Ok(())
}

fn add_node(redo: &mut Redo, r: &Rec) -> Result<()> {
    let d = &r.main;
    let (off, off_new, new_page) = (u16_at(d, 0), u16_at(d, 2), d[4] != 0);
    let parent_blk = d[5] as i8;
    let (off_parent, node_i) = (u16_at(d, 6), u16_at(d, 8));
    let (xid, is_build) = state(d, 12);
    let inner = &d[20..];
    let inner = &inner[..inner_size(inner)];
    if r.block(1).is_none() {
        if let Some(p) = redo.page(r, 0)? {
            replace_item(&mut p[..], off, inner)?;
        }
        return Ok(());
    }
    let new_blk = blkno(r, 1);
    let link = (new_blk, off_new);
    if let Some(p) = redo.page(r, 1)? {
        if new_page {
            init_page(&mut p[..], 0);
        }
        add_or_replace(&mut p[..], inner, off_new)?;
        if parent_blk == 1 {
            link_parent(&mut p[..], off_parent, node_i, link)?;
        }
    }
    if let Some(p) = redo.page(r, 0)? {
        let dt = if is_build {
            form_dead(PLACEHOLDER, (INVALID_BLOCK, 0), 0)
        } else {
            form_dead(REDIRECT, link, xid)
        };
        replace_item(&mut p[..], off, &dt)?;
        if is_build {
            inc_placeholder(&mut p[..]);
        } else {
            inc_redirection(&mut p[..]);
        }
        if parent_blk == 0 {
            link_parent(&mut p[..], off_parent, node_i, link)?;
        }
    }
    if parent_blk == 2
        && let Some(p) = redo.page(r, 2)?
    {
        link_parent(&mut p[..], off_parent, node_i, link)?;
    }
    Ok(())
}

fn split_tuple(redo: &mut Redo, r: &Rec) -> Result<()> {
    let d = &r.main;
    let (off_prefix, off_postfix) = (u16_at(d, 0), u16_at(d, 2));
    let (new_page, same) = (d[4] != 0, d[5] != 0);
    let prefix = &d[6..6 + inner_size(&d[6..])];
    let at = 6 + prefix.len();
    let postfix = &d[at..at + inner_size(&d[at..])];
    if !same && let Some(p) = redo.page(r, 1)? {
        if new_page {
            init_page(&mut p[..], 0);
        }
        add_or_replace(&mut p[..], postfix, off_postfix)?;
    }
    if let Some(p) = redo.page(r, 0)? {
        replace_item(&mut p[..], off_prefix, prefix)?;
        if same {
            add_or_replace(&mut p[..], postfix, off_postfix)?;
        }
    }
    Ok(())
}

fn picksplit(redo: &mut Redo, r: &Rec) -> Result<()> {
    let d = &r.main;
    let root_split = d[0] != 0;
    let (n_delete, n_insert) = (u16_at(d, 2) as usize, u16_at(d, 4) as usize);
    let (init_src, init_dest) = (d[6] != 0, d[7] != 0);
    let off_inner = u16_at(d, 8);
    let (init_inner, nulls, inner_is_parent) = (d[10] != 0, d[11] != 0, d[12] != 0);
    let (off_parent, node_i) = (u16_at(d, 14), u16_at(d, 16));
    let (xid, is_build) = state(d, 20);
    let to_delete = offs(d, 28, n_delete);
    let mut at = 28 + 2 * n_delete;
    let to_insert = offs(d, at, n_insert);
    at += 2 * n_insert;
    let select = d[at..at + n_insert].to_vec();
    at += n_insert;
    let inner = &d[at..at + inner_size(&d[at..])];
    at += inner.len();
    let mut leafs = Vec::with_capacity(n_insert);
    for _ in 0..n_insert {
        let n = leaf_len(&d[at..]);
        leafs.push(&d[at..at + n]);
        at += n;
    }
    let inner_blk = blkno(r, 2);
    let leaf_flags = SPGIST_LEAF | if nulls { SPGIST_NULLS } else { 0 };
    if !root_split && let Some(p) = redo.page(r, 0)? {
        if init_src {
            init_page(&mut p[..], leaf_flags);
        } else if !is_build {
            multi_delete(
                &mut p[..],
                &to_delete,
                REDIRECT,
                PLACEHOLDER,
                (inner_blk, off_inner),
                xid,
            )?;
        } else {
            multi_delete(
                &mut p[..],
                &to_delete,
                PLACEHOLDER,
                PLACEHOLDER,
                (INVALID_BLOCK, 0),
                0,
            )?;
        }
        for i in (0..n_insert).filter(|&i| select[i] == 0) {
            add_or_replace(&mut p[..], leafs[i], to_insert[i])?;
        }
    }
    if r.block(1).is_some()
        && let Some(p) = redo.page(r, 1)?
    {
        if init_dest {
            init_page(&mut p[..], leaf_flags);
        }
        for i in (0..n_insert).filter(|&i| select[i] != 0) {
            add_or_replace(&mut p[..], leafs[i], to_insert[i])?;
        }
    }
    if let Some(p) = redo.page(r, 2)? {
        if init_inner {
            init_page(&mut p[..], if nulls { SPGIST_NULLS } else { 0 });
        }
        add_or_replace(&mut p[..], inner, off_inner)?;
        if inner_is_parent {
            link_parent(&mut p[..], off_parent, node_i, (inner_blk, off_inner))?;
        }
    }
    if r.block(3).is_some()
        && let Some(p) = redo.page(r, 3)?
    {
        link_parent(&mut p[..], off_parent, node_i, (inner_blk, off_inner))?;
    }
    Ok(())
}

/// `spgRedoVacuumLeaf` (and what `vacuumLeafPage` does to the page).
pub(crate) fn apply_vacuum_leaf(
    p: &mut [u8],
    to_dead: &[u16],
    to_placeholder: &[u16],
    move_src: &[u16],
    move_dest: &[u16],
    chain_src: &[u16],
    chain_dest: &[u16],
) -> Result<()> {
    let none = (INVALID_BLOCK, 0);
    multi_delete(p, to_dead, DEAD, DEAD, none, 0)?;
    multi_delete(p, to_placeholder, PLACEHOLDER, PLACEHOLDER, none, 0)?;
    for (&s, &d) in move_src.iter().zip(move_dest) {
        let (a, b) = (
            page::HEADER_SIZE + 4 * (s as usize - 1),
            page::HEADER_SIZE + 4 * (d as usize - 1),
        );
        let (x, y) = (u32_at(p, a), u32_at(p, b));
        put32(p, a, y);
        put32(p, b, x);
    }
    multi_delete(p, move_src, PLACEHOLDER, PLACEHOLDER, none, 0)?;
    for (&s, &d) in chain_src.iter().zip(chain_dest) {
        set_leaf_next(item_mut(p, s), d);
    }
    Ok(())
}

fn vacuum_leaf(redo: &mut Redo, r: &Rec) -> Result<()> {
    let d = &r.main;
    let n: Vec<usize> = (0..4).map(|i| u16_at(d, 2 * i) as usize).collect();
    let mut at = 16;
    let mut take = |k: usize| {
        let v = offs(d, at, k);
        at += 2 * k;
        v
    };
    let to_dead = take(n[0]);
    let to_ph = take(n[1]);
    let ms = take(n[2]);
    let md = take(n[2]);
    let cs = take(n[3]);
    let cd = take(n[3]);
    if let Some(p) = redo.page(r, 0)? {
        apply_vacuum_leaf(&mut p[..], &to_dead, &to_ph, &ms, &md, &cs, &cd)?;
    }
    Ok(())
}

fn vacuum_root(redo: &mut Redo, r: &Rec) -> Result<()> {
    let d = &r.main;
    let to_delete = offs(d, 12, u16_at(d, 0) as usize);
    if let Some(p) = redo.page(r, 0)? {
        crate::hash::multi_delete(&mut p[..], &to_delete);
    }
    Ok(())
}

/// What `spgRedoVacuumRedirect` (and `vacuumRedirectAndPlaceholder`) do
/// to the page.
pub(crate) fn apply_vacuum_redirect(p: &mut [u8], to_placeholder: &[u16], first_placeholder: u16) {
    for &o in to_placeholder {
        let t = item_mut(p, o);
        let w = u32_at(t, 0) & !3 | PLACEHOLDER;
        put32(t, 0, w);
        write_tid(t, 6, (INVALID_BLOCK, 0));
    }
    let n = to_placeholder.len() as u16;
    set_n_redirection(p, n_redirection(p) - n);
    set_n_placeholder(p, n_placeholder(p) + n);
    if first_placeholder != 0 {
        let max = page::max_offset(p);
        let del: Vec<u16> = (first_placeholder..=max).collect();
        set_n_placeholder(p, n_placeholder(p) - del.len() as u16);
        crate::hash::multi_delete(p, &del);
    }
}

fn vacuum_redirect(redo: &mut Redo, r: &Rec) -> Result<()> {
    let d = &r.main;
    let (n, first) = (u16_at(d, 0) as usize, u16_at(d, 2));
    let to_ph = offs(d, 10, n);
    if let Some(p) = redo.page(r, 0)? {
        apply_vacuum_redirect(&mut p[..], &to_ph, first);
    }
    Ok(())
}

/// `spg_redo`.
pub(crate) fn spg_redo(redo: &mut Redo, r: &Rec) -> Result<bool> {
    match r.op() {
        XLOG_SPGIST_ADD_LEAF => add_leaf(redo, r)?,
        XLOG_SPGIST_MOVE_LEAFS => move_leafs(redo, r)?,
        XLOG_SPGIST_ADD_NODE => add_node(redo, r)?,
        XLOG_SPGIST_SPLIT_TUPLE => split_tuple(redo, r)?,
        XLOG_SPGIST_PICKSPLIT => picksplit(redo, r)?,
        XLOG_SPGIST_VACUUM_LEAF => vacuum_leaf(redo, r)?,
        XLOG_SPGIST_VACUUM_ROOT => vacuum_root(redo, r)?,
        XLOG_SPGIST_VACUUM_REDIRECT => vacuum_redirect(redo, r)?,
        _ => return Ok(false),
    }
    Ok(true)
}
