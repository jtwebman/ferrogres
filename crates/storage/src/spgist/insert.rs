//! Inserting into an SP-GiST index (src/backend/access/spgist/
//! spgdoinsert.c `spgdoinsert` and its actions; spginsert.c build,
//! buildempty and insert). Every action logs the record stock's does
//! (spgxlog.h), except during a build, whose pages are logged whole at
//! the end (`log_newpage_range`).

use super::xlog::*;
use super::*;
use crate::xact::Transaction;
use crate::xlog::{REGBUF_STANDARD, REGBUF_WILL_INIT};
use types::spgist::{Choose, ChooseIn, PickSplit};

/// `SPPageDesc` without the buffer: a block, a tuple on it and the node
/// followed from it.
#[derive(Clone, Copy, Debug)]
struct Desc {
    blkno: u32,
    offnum: u16,
    node: usize,
}

fn unexpected_state(s: u32) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "unexpected SPGiST tuple state: %d", s as i32
    )
}

fn too_big(ix: &SpgIndex, size: usize) -> errors::PgError {
    error!(
        sqlstate::PROGRAM_LIMIT_EXCEEDED,
        "index row size %zu exceeds maximum %zu for index \"%s\"",
        size - ITEMID,
        PAGE_CAPACITY - ITEMID,
        &ix.name
    )
    .hint(
        "Values larger than a buffer page cannot be indexed.",
        vec![],
    )
}

/// `spgxlogState`.
fn put_state(v: &mut Vec<u8>, r: &Rel) {
    v.extend_from_slice(&r.xid.to_le_bytes());
    v.push(r.is_build as u8);
    v.extend_from_slice(&[0; 3]);
}
fn p16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn offsets(v: &mut Vec<u8>, offs: &[u16]) {
    for &o in offs {
        p16(v, o);
    }
}

impl Rel<'_> {
    /// `saveNodeLink`.
    fn save_node_link(&mut self, parent: &Desc, link: Tid) -> Result<()> {
        let p = self.page(parent.blkno)?;
        update_node_link(item_mut(&mut p[..], parent.offnum), parent.node, link)
    }

    /// The tuple at `off` of block `blk`, copied.
    fn tuple(&mut self, blk: u32, off: u16) -> Result<Vec<u8>> {
        Ok(item(&self.read(blk)?[..], off).to_vec())
    }

    /// `addLeafTuple`.
    fn add_leaf_tuple(
        &mut self,
        mut leaf: Vec<u8>,
        current: &mut Desc,
        parent: Option<&Desc>,
        is_nulls: bool,
        is_new: bool,
    ) -> Result<()> {
        let off_leaf;
        let (mut off_head, mut off_parent, mut node_i) = (0u16, 0u16, 0u16);
        if current.offnum == 0 || block_is_root(current.blkno) {
            set_leaf_next(&mut leaf, 0);
            current.offnum = add_new_item(&mut self.page(current.blkno)?[..], &leaf, None)?;
            off_leaf = current.offnum;
            if let Some(par) = parent {
                off_parent = par.offnum;
                node_i = par.node as u16;
                self.save_node_link(par, (current.blkno, current.offnum))?;
            }
        } else {
            let head = self.tuple(current.blkno, current.offnum)?;
            match tupstate(&head) {
                LIVE => {
                    set_leaf_next(&mut leaf, leaf_next(&head));
                    let p = self.page(current.blkno)?;
                    let off = add_new_item(&mut p[..], &leaf, None)?;
                    set_leaf_next(item_mut(&mut p[..], current.offnum), off);
                    off_leaf = off;
                    off_head = current.offnum;
                }
                DEAD => {
                    set_leaf_next(&mut leaf, 0);
                    replace_item(&mut self.page(current.blkno)?[..], current.offnum, &leaf)?;
                    off_leaf = current.offnum;
                    off_head = current.offnum;
                }
                s => return Err(unexpected_state(s)),
            }
        }
        let mut main = vec![is_new as u8, is_nulls as u8];
        for v in [off_leaf, off_head, off_parent, node_i] {
            p16(&mut main, v);
        }
        main.extend_from_slice(&leaf);
        let mut rec = self.record(XLOG_SPGIST_ADD_LEAF, main);
        let f = REGBUF_STANDARD | if is_new { REGBUF_WILL_INIT } else { 0 };
        Rel::block(&mut rec, self.ix, self.fork, 0, current.blkno, f);
        if off_parent != 0 {
            let par = parent.unwrap();
            Rel::block(&mut rec, self.ix, self.fork, 1, par.blkno, REGBUF_STANDARD);
        }
        self.commit(Some(rec))
    }

    /// `checkSplitConditions`: the space and number of the live tuples of
    /// the chain.
    fn check_split_conditions(&mut self, current: &Desc) -> Result<(usize, usize)> {
        if block_is_root(current.blkno) {
            return Ok((BLCKSZ, 0));
        }
        let p = self.read(current.blkno)?;
        let (mut n, mut total) = (0, 0);
        let mut i = current.offnum;
        while i != 0 {
            let it = item(&p[..], i);
            match tupstate(it) {
                LIVE => {
                    n += 1;
                    total += leaf_size(it) + ITEMID;
                }
                DEAD => {}
                s => return Err(unexpected_state(s)),
            }
            i = leaf_next(it);
        }
        Ok((total, n))
    }

    /// `moveLeafs`: the chain plus the new tuple onto another page.
    fn move_leafs(
        &mut self,
        current: &Desc,
        parent: &Desc,
        mut new_leaf: Vec<u8>,
        is_nulls: bool,
    ) -> Result<()> {
        let mut to_delete = Vec::new();
        let mut size = new_leaf.len() + ITEMID;
        let mut replace_dead = false;
        {
            let p = self.read(current.blkno)?;
            let mut i = current.offnum;
            while i != 0 {
                let it = item(&p[..], i);
                match tupstate(it) {
                    LIVE => {
                        to_delete.push(i);
                        size += leaf_size(it) + ITEMID;
                    }
                    DEAD => {
                        to_delete.push(i);
                        replace_dead = true;
                    }
                    s => return Err(unexpected_state(s)),
                }
                i = leaf_next(it);
            }
        }
        let nulls = if is_nulls { GBUF_NULLS } else { 0 };
        let (nblk, new_page) = self.get_buffer(GBUF_LEAF | nulls, size)?;
        let mut to_insert = Vec::new();
        let mut leafdata = Vec::new();
        let (mut r, mut start) = (0u16, 0u16);
        if !replace_dead {
            for &d in &to_delete {
                // set in place, as stock does: the deleted tuples' old
                // bytes stay in the page's free space
                set_leaf_next(item_mut(&mut self.page(current.blkno)?[..], d), r);
                let it = self.tuple(current.blkno, d)?;
                r = add_new_item(&mut self.page(nblk)?[..], &it, Some(&mut start))?;
                to_insert.push(r);
                leafdata.extend_from_slice(&it);
            }
        }
        set_leaf_next(&mut new_leaf, r);
        r = add_new_item(&mut self.page(nblk)?[..], &new_leaf, Some(&mut start))?;
        to_insert.push(r);
        leafdata.extend_from_slice(&new_leaf);
        let first = if self.is_build { PLACEHOLDER } else { REDIRECT };
        let xid = self.xid;
        multi_delete(
            &mut self.page(current.blkno)?[..],
            &to_delete,
            first,
            PLACEHOLDER,
            (nblk, r),
            xid,
        )?;
        self.save_node_link(parent, (nblk, r))?;

        let mut main = Vec::new();
        p16(&mut main, to_delete.len() as u16);
        main.extend_from_slice(&[new_page as u8, replace_dead as u8, is_nulls as u8, 0]);
        p16(&mut main, parent.offnum);
        p16(&mut main, parent.node as u16);
        main.extend_from_slice(&[0; 2]);
        put_state(&mut main, self);
        offsets(&mut main, &to_delete);
        offsets(&mut main, &to_insert);
        main.extend_from_slice(&leafdata);
        let mut rec = self.record(XLOG_SPGIST_MOVE_LEAFS, main);
        let (ix, fork) = (self.ix, self.fork);
        Rel::block(&mut rec, ix, fork, 0, current.blkno, REGBUF_STANDARD);
        let f = REGBUF_STANDARD | if new_page { REGBUF_WILL_INIT } else { 0 };
        Rel::block(&mut rec, ix, fork, 1, nblk, f);
        Rel::block(&mut rec, ix, fork, 2, parent.blkno, REGBUF_STANDARD);
        self.commit(Some(rec))?;
        self.set_last_used(nblk)
    }

    /// `doPickSplit`: split the leaf chain (or root page) plus the new
    /// tuple under a new inner tuple; `current` then points at it.
    /// Returns whether the new tuple went in too.
    #[allow(clippy::too_many_arguments, clippy::needless_range_loop)]
    fn do_picksplit(
        &mut self,
        current: &mut Desc,
        parent: Option<&Desc>,
        new_leaf: Vec<u8>,
        level: u32,
        is_nulls: bool,
        is_new: bool,
    ) -> Result<bool> {
        let ix = self.ix;
        let cur_blk = current.blkno;
        let root = block_is_root(cur_blk);
        let mut datums = Vec::new();
        let mut old_leafs: Vec<Vec<u8>> = Vec::new();
        let mut to_delete = Vec::new();
        let mut space_to_delete = 0usize;
        {
            let p = self.read(cur_blk)?;
            let max = page::max_offset(&p[..]);
            let mut take = |it: &[u8]| -> Result<()> {
                if !is_nulls {
                    datums.push(leaf_datum(ix, it)?);
                }
                old_leafs.push(it.to_vec());
                Ok(())
            };
            if root {
                for i in 1..=max {
                    let it = item(&p[..], i);
                    if tupstate(it) != LIVE {
                        return Err(unexpected_state(tupstate(it)));
                    }
                    take(it)?;
                    to_delete.push(i);
                    space_to_delete += leaf_size(it) + ITEMID;
                }
            } else {
                let mut i = current.offnum;
                while i != 0 {
                    let it = item(&p[..], i);
                    match tupstate(it) {
                        LIVE => {
                            take(it)?;
                            to_delete.push(i);
                            space_to_delete += leaf_size(it) - SGDTSIZE;
                        }
                        DEAD => to_delete.push(i),
                        s => return Err(unexpected_state(s)),
                    }
                    i = leaf_next(it);
                }
            }
        }
        let n_old = old_leafs.len();
        if !is_nulls {
            datums.push(leaf_datum(ix, &new_leaf)?);
        }
        old_leafs.push(new_leaf);
        let n_tuples = old_leafs.len();

        let mut out = if is_nulls {
            PickSplit {
                prefix: None,
                n_nodes: 1,
                labels: None,
                map: vec![0; n_tuples],
                leaf_datums: Vec::new(),
            }
        } else {
            ix.ops.picksplit(&datums, level)?
        };
        let mut new_leafs = Vec::with_capacity(n_tuples);
        let mut total = 0usize;
        for (i, old) in old_leafs.iter().enumerate() {
            let mut vals = if ix.atts.len() > 1 {
                deform_leaf(ix, old, is_nulls)?
            } else {
                vec![None]
            };
            vals[0] = if is_nulls {
                None
            } else {
                Some(out.leaf_datums[i].clone())
            };
            let t = form_leaf(ix, leaf_heap_tid(old), &vals)?;
            total += t.len() + ITEMID;
            new_leafs.push(t);
        }
        let (all_the_same, include_new) = check_all_the_same(&mut out, total > PAGE_CAPACITY);
        let max_to_include = if include_new {
            n_tuples
        } else {
            total -= new_leafs[n_tuples - 1].len() + ITEMID;
            n_tuples - 1
        };
        let nodes: Vec<Vec<u8>> = (0..out.n_nodes)
            .map(|i| form_node(ix, out.labels.as_ref().map(|l| &l[i])))
            .collect();
        let mut inner = form_inner(ix, out.prefix.as_ref(), &nodes)?;
        set_all_the_same(&mut inner, all_the_same);
        let mut leaf_sizes = vec![0usize; out.n_nodes];
        for i in 0..max_to_include {
            let n = out.map[i];
            if n >= out.n_nodes {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "inconsistent result of SPGiST picksplit function"
                ));
            }
            leaf_sizes[n] += new_leafs[i].len() + ITEMID;
        }

        // where the inner tuple goes
        let nulls = if is_nulls { GBUF_NULLS } else { 0 };
        let mut init_inner = false;
        let inner_blk = match parent {
            Some(par)
                if !block_is_root(par.blkno)
                    && page_free(&self.read(par.blkno)?[..], 1) >= inner.len() + ITEMID =>
            {
                Some(par.blkno)
            }
            Some(par) => {
                let (b, n) = self.get_buffer(
                    gbuf_inner_parity(par.blkno + 1) | nulls,
                    inner.len() + ITEMID,
                )?;
                init_inner = n;
                Some(b)
            }
            None => None,
        };

        // where the leaf tuples go
        let current_free = if root {
            0
        } else {
            exact_free(&self.read(cur_blk)?[..]) + space_to_delete
        };
        let mut init_dest = false;
        let mut n_to_insert = n_old;
        let mut inserted_new = false;
        let mut new_leaf_blk = None;
        let mut select = Vec::new();
        if total <= current_free {
            if include_new {
                n_to_insert += 1;
                inserted_new = true;
            }
            select = vec![0u8; n_to_insert];
        } else if n_tuples == 1 && total > PAGE_CAPACITY {
            // a lone tuple too big for a page: only the inner tuple
        } else {
            let (b, n) = self.get_buffer(GBUF_LEAF | nulls, total.min(PAGE_CAPACITY))?;
            init_dest = n;
            new_leaf_blk = Some(b);
            let new_free = exact_free(&self.read(b)?[..]) as isize;
            let place = |sizes: &[usize]| {
                let (mut cur, mut new) = (current_free as isize, new_free);
                let sel: Vec<u8> = sizes
                    .iter()
                    .map(|&s| {
                        if s as isize <= cur {
                            cur -= s as isize;
                            0
                        } else {
                            new -= s as isize;
                            1
                        }
                    })
                    .collect();
                (sel, cur >= 0 && new >= 0)
            };
            let fail = || {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "failed to divide leaf tuple groups across pages"
                )
            };
            let (mut node_sel, ok) = place(&leaf_sizes);
            if ok {
                if include_new {
                    n_to_insert += 1;
                    inserted_new = true;
                }
            } else if include_new {
                let n = out.map[n_tuples - 1];
                leaf_sizes[n] -= new_leafs[n_tuples - 1].len() + ITEMID;
                let (s, ok) = place(&leaf_sizes);
                if !ok {
                    return Err(fail());
                }
                node_sel = s;
            } else {
                return Err(fail());
            }
            select = (0..n_to_insert).map(|i| node_sel[out.map[i]]).collect();
        }

        let mut n_delete = 0;
        let mut init_src = is_new;
        let mut redirect_pos = 0u16;
        if !root {
            let (is_build, xid) = (self.is_build, self.xid);
            let p = self.page(cur_blk)?;
            if is_build
                && to_delete.len() + n_placeholder(&p[..]) as usize
                    == page::max_offset(&p[..]) as usize
            {
                init_page(
                    &mut p[..],
                    SPGIST_LEAF | if is_nulls { SPGIST_NULLS } else { 0 },
                );
                init_src = true;
            } else if is_new {
                // a new page has nothing to delete
            } else {
                n_delete = to_delete.len();
                if !is_build {
                    if let Some(&f) = to_delete.first() {
                        redirect_pos = f;
                    }
                    multi_delete(
                        &mut p[..],
                        &to_delete,
                        REDIRECT,
                        PLACEHOLDER,
                        (METAPAGE_BLKNO, 1),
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
            }
        }

        let mut starts = [0u16; 2];
        let mut links: Vec<Option<Tid>> = vec![None; out.n_nodes];
        let mut to_insert = Vec::with_capacity(n_to_insert);
        let mut leafdata = Vec::new();
        for i in 0..n_to_insert {
            let mut it = new_leafs[i].clone();
            let sel = select[i] as usize;
            let leaf_blk = if sel == 1 {
                new_leaf_blk.unwrap()
            } else {
                cur_blk
            };
            let n = out.map[i];
            set_leaf_next(&mut it, links[n].map_or(0, |l| l.1));
            let off = add_new_item(&mut self.page(leaf_blk)?[..], &it, Some(&mut starts[sel]))?;
            to_insert.push(off);
            links[n] = Some((leaf_blk, off));
            leafdata.extend_from_slice(&it);
        }
        for (n, l) in links.iter().enumerate() {
            if let Some(l) = l {
                update_node_link(&mut inner, n, *l)?;
            }
        }

        let save = *current;
        let save_valid;
        let inner_is_parent;
        let (off_parent, node_i);
        match (parent, inner_blk) {
            (Some(par), Some(ib)) => {
                current.blkno = ib;
                current.offnum = add_new_item(&mut self.page(ib)?[..], &inner, None)?;
                inner_is_parent = par.blkno == ib;
                off_parent = par.offnum;
                node_i = par.node as u16;
                self.save_node_link(par, (current.blkno, current.offnum))?;
                if redirect_pos != 0 {
                    let p = self.page(save.blkno)?;
                    write_tid(
                        item_mut(&mut p[..], redirect_pos),
                        6,
                        (current.blkno, current.offnum),
                    );
                }
                save_valid = true;
            }
            _ => {
                let p = self.page(cur_blk)?;
                init_page(&mut p[..], if is_nulls { SPGIST_NULLS } else { 0 });
                init_inner = true;
                inner_is_parent = false;
                current.offnum = add_item_at(&mut p[..], &inner, 0)?;
                if current.offnum != 1 {
                    return Err(add_failed(inner.len()));
                }
                off_parent = 0;
                node_i = 0;
                save_valid = false;
            }
        }

        let mut main = vec![root as u8, 0];
        p16(&mut main, n_delete as u16);
        p16(&mut main, n_to_insert as u16);
        main.extend_from_slice(&[init_src as u8, init_dest as u8]);
        p16(&mut main, current.offnum);
        main.extend_from_slice(&[init_inner as u8, is_nulls as u8, inner_is_parent as u8, 0]);
        p16(&mut main, off_parent);
        p16(&mut main, node_i);
        main.extend_from_slice(&[0; 2]);
        put_state(&mut main, self);
        offsets(&mut main, &to_delete[..n_delete]);
        offsets(&mut main, &to_insert);
        main.extend_from_slice(&select[..n_to_insert]);
        main.extend_from_slice(&inner);
        main.extend_from_slice(&leafdata);
        let mut rec = self.record(XLOG_SPGIST_PICKSPLIT, main);
        let fork = self.fork;
        let wi = |init: bool| REGBUF_STANDARD | if init { REGBUF_WILL_INIT } else { 0 };
        if save_valid {
            Rel::block(&mut rec, ix, fork, 0, save.blkno, wi(init_src));
        }
        if let Some(b) = new_leaf_blk {
            Rel::block(&mut rec, ix, fork, 1, b, wi(init_dest));
        }
        Rel::block(&mut rec, ix, fork, 2, current.blkno, wi(init_inner));
        if let Some(par) = parent
            && par.blkno != current.blkno
        {
            Rel::block(&mut rec, ix, fork, 3, par.blkno, REGBUF_STANDARD);
        }
        self.commit(Some(rec))?;
        if let Some(b) = new_leaf_blk {
            self.set_last_used(b)?;
        }
        if save_valid {
            self.set_last_used(save.blkno)?;
        }
        Ok(inserted_new)
    }

    /// `spgAddNodeAction`.
    fn add_node_action(
        &mut self,
        inner: &[u8],
        current: &mut Desc,
        parent: Option<&Desc>,
        node_n: usize,
        label: &Datum,
    ) -> Result<()> {
        let ix = self.ix;
        let new_inner = add_node(ix, inner, label, node_n)?;
        let mut main = Vec::new();
        let state = |main: &mut Vec<u8>, r: &Rel| {
            main.extend_from_slice(&[0; 2]);
            put_state(main, r);
        };
        let free = exact_free(&self.read(current.blkno)?[..]);
        if free >= new_inner.len().saturating_sub(inner.len()) {
            replace_item(
                &mut self.page(current.blkno)?[..],
                current.offnum,
                &new_inner,
            )?;
            p16(&mut main, current.offnum);
            p16(&mut main, 0);
            main.extend_from_slice(&[0, 0xFF]);
            p16(&mut main, 0);
            p16(&mut main, 0);
            state(&mut main, self);
            main.extend_from_slice(&new_inner);
            let mut rec = self.record(XLOG_SPGIST_ADD_NODE, main);
            Rel::block(&mut rec, ix, self.fork, 0, current.blkno, REGBUF_STANDARD);
            return self.commit(Some(rec));
        }
        if block_is_root(current.blkno) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "cannot enlarge root tuple any more"
            ));
        }
        let par = *parent.expect("parent of a non-root inner tuple");
        let save = *current;
        let (nb, new_page) =
            self.get_buffer(gbuf_inner_parity(current.blkno), new_inner.len() + ITEMID)?;
        current.blkno = nb;
        if nb == save.blkno {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "SPGiST new buffer shouldn't be same as old buffer"
            ));
        }
        let parent_blk: i8 = if par.blkno == save.blkno {
            0
        } else if par.blkno == nb {
            1
        } else {
            2
        };
        current.offnum = add_new_item(&mut self.page(nb)?[..], &new_inner, None)?;
        self.save_node_link(&par, (nb, current.offnum))?;
        let dt = if self.is_build {
            form_dead(PLACEHOLDER, (INVALID_BLOCK, 0), 0)
        } else {
            form_dead(REDIRECT, (nb, current.offnum), self.xid)
        };
        let is_build = self.is_build;
        let p = self.page(save.blkno)?;
        replace_item(&mut p[..], save.offnum, &dt)?;
        if is_build {
            inc_placeholder(&mut p[..]);
        } else {
            inc_redirection(&mut p[..]);
        }
        p16(&mut main, save.offnum);
        p16(&mut main, current.offnum);
        main.extend_from_slice(&[new_page as u8, parent_blk as u8]);
        p16(&mut main, par.offnum);
        p16(&mut main, par.node as u16);
        state(&mut main, self);
        main.extend_from_slice(&new_inner);
        let mut rec = self.record(XLOG_SPGIST_ADD_NODE, main);
        let fork = self.fork;
        Rel::block(&mut rec, ix, fork, 0, save.blkno, REGBUF_STANDARD);
        let f = REGBUF_STANDARD | if new_page { REGBUF_WILL_INIT } else { 0 };
        Rel::block(&mut rec, ix, fork, 1, nb, f);
        if parent_blk == 2 {
            Rel::block(&mut rec, ix, fork, 2, par.blkno, REGBUF_STANDARD);
        }
        self.commit(Some(rec))?;
        if save.blkno != current.blkno && save.blkno != par.blkno {
            self.set_last_used(save.blkno)?;
        }
        Ok(())
    }

    /// `spgSplitNodeAction`.
    #[allow(clippy::too_many_arguments)]
    fn split_node_action(
        &mut self,
        inner: &[u8],
        current: &Desc,
        prefix_prefix: Option<&Datum>,
        prefix_labels: Option<&[Datum]>,
        prefix_nnodes: usize,
        child_node: usize,
        postfix_prefix: Option<&Datum>,
    ) -> Result<()> {
        let ix = self.ix;
        if prefix_nnodes == 0 || prefix_nnodes > 0x1FFF {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "invalid number of prefix nodes: %d", prefix_nnodes as i32
            ));
        }
        if child_node >= prefix_nnodes {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "invalid child node number: %d", child_node as i32
            ));
        }
        let nodes: Vec<Vec<u8>> = (0..prefix_nnodes)
            .map(|i| form_node(ix, prefix_labels.map(|l| &l[i])))
            .collect();
        let mut prefix = form_inner(ix, prefix_prefix, &nodes)?;
        if prefix.len() > inner.len() {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "SPGiST inner-tuple split must not produce longer prefix"
            ));
        }
        let old_nodes: Vec<Vec<u8>> = inner_nodes(inner)
            .into_iter()
            .map(|(at, sz)| inner[at..at + sz].to_vec())
            .collect();
        let mut postfix = form_inner(ix, postfix_prefix, &old_nodes)?;
        set_all_the_same(&mut postfix, inner_all_the_same(inner));
        let mut new_blk = None;
        let mut new_page = false;
        let free = page_free(&self.read(current.blkno)?[..], 1);
        if block_is_root(current.blkno)
            || free + inner.len() < prefix.len() + postfix.len() + ITEMID
        {
            let (b, n) =
                self.get_buffer(gbuf_inner_parity(current.blkno + 1), postfix.len() + ITEMID)?;
            new_blk = Some(b);
            new_page = n;
        }
        replace_item(&mut self.page(current.blkno)?[..], current.offnum, &prefix)?;
        let post_blk = new_blk.unwrap_or(current.blkno);
        let post_off = add_new_item(&mut self.page(post_blk)?[..], &postfix, None)?;
        update_node_link(&mut prefix, child_node, (post_blk, post_off))?;
        let p = self.page(current.blkno)?;
        update_node_link(
            item_mut(&mut p[..], current.offnum),
            child_node,
            (post_blk, post_off),
        )?;
        let mut main = Vec::new();
        p16(&mut main, current.offnum);
        p16(&mut main, post_off);
        main.extend_from_slice(&[new_page as u8, new_blk.is_none() as u8]);
        main.extend_from_slice(&prefix);
        main.extend_from_slice(&postfix);
        let mut rec = self.record(XLOG_SPGIST_SPLIT_TUPLE, main);
        let fork = self.fork;
        Rel::block(&mut rec, ix, fork, 0, current.blkno, REGBUF_STANDARD);
        if let Some(b) = new_blk {
            let f = REGBUF_STANDARD | if new_page { REGBUF_WILL_INIT } else { 0 };
            Rel::block(&mut rec, ix, fork, 1, b, f);
        }
        self.commit(Some(rec))?;
        if let Some(b) = new_blk {
            self.set_last_used(b)?;
        }
        Ok(())
    }

    /// The node an allTheSame inner tuple's insert goes down (stock picks
    /// one at random).
    fn random_node(&mut self, n: usize) -> usize {
        let mut x = self.prng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.prng = x;
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) % n as u64) as usize
    }

    /// `spgdoinsert`: `values` are the index columns (key first). `false`:
    /// a page was locked by someone else: the row is not in yet, start over.
    pub(crate) fn doinsert(&mut self, tid: Tid, values: &[Option<Datum>]) -> Result<bool> {
        let ix = self.ix;
        let is_null = values[0].is_none();
        let mut leaf_vals = values.to_vec();
        if let Some(v) = &values[0]
            && let Some(c) = ix.ops.compress(v)?
        {
            leaf_vals[0] = Some(c);
        }
        let mut leaf_size = leaf_tuple_size(ix, &leaf_vals)? + ITEMID;
        if leaf_size > PAGE_CAPACITY && (is_null || !ix.config.long_values_ok) {
            return Err(too_big(ix, leaf_size));
        }
        let mut best_leaf_size = leaf_size;
        let mut no_progress = 0;
        let mut level = 0u32;
        let nulls = if is_null { GBUF_NULLS } else { 0 };
        let mut current = Desc {
            blkno: if is_null { NULL_BLKNO } else { ROOT_BLKNO },
            offnum: 1,
            node: 0,
        };
        let mut parent: Option<Desc> = None;
        'outer: loop {
            // two levels locked at a time: the parent's page and the
            // current one; the child conditionally (cross-linked pages of
            // two branches could deadlock): if someone has it, let go of
            // everything and start over
            let keep = parent.map(|p| p.blkno);
            self.release_except(keep)?;
            let mut is_new = false;
            if current.blkno == INVALID_BLOCK {
                let (b, n) = self.get_buffer(GBUF_LEAF | nulls, leaf_size.min(PAGE_CAPACITY))?;
                current.blkno = b;
                is_new = n;
            } else if keep.is_none() {
                self.lock(current.blkno)?;
            } else if keep != Some(current.blkno) && !self.try_lock(current.blkno)? {
                self.release_except(None)?;
                return Ok(false);
            }
            let p = self.read(current.blkno)?;
            if stores_nulls(&p[..]) != is_null {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "SPGiST index page %u has wrong nulls flag", current.blkno
                ));
            }
            if is_leaf(&p[..]) {
                let free = page_free(&p[..], 1);
                let leaf = form_leaf(ix, tid, &leaf_vals)?;
                if leaf.len() + ITEMID <= free {
                    self.add_leaf_tuple(leaf, &mut current, parent.as_ref(), is_null, is_new)?;
                    break;
                }
                let (split_size, n_split) = self.check_split_conditions(&current)?;
                if split_size < PAGE_CAPACITY / 2
                    && n_split < 64
                    && leaf.len() + ITEMID + split_size <= PAGE_CAPACITY
                {
                    self.move_leafs(&current, parent.as_ref().unwrap(), leaf, is_null)?;
                    break;
                }
                if self.do_picksplit(&mut current, parent.as_ref(), leaf, level, is_null, is_new)? {
                    break;
                }
            }
            // process_inner_tuple
            loop {
                let inner = self.tuple(current.blkno, current.offnum)?;
                let all_the_same = inner_all_the_same(&inner);
                let n_nodes = inner_nnodes(&inner);
                let labels = node_labels(ix, &inner)?;
                let mut out = if is_null {
                    Choose::Match {
                        node: 0,
                        level_add: 0,
                        rest: Datum::ByVal(0),
                    }
                } else {
                    let prefix = inner_prefix(ix, &inner)?;
                    ix.ops.choose(&ChooseIn {
                        datum: values[0].as_ref().unwrap(),
                        leaf_datum: leaf_vals[0].as_ref().unwrap(),
                        level,
                        all_the_same,
                        prefix: prefix.as_ref(),
                        n_nodes,
                        labels: labels.as_deref(),
                    })?
                };
                if all_the_same {
                    match &mut out {
                        Choose::AddNode { .. } => {
                            return Err(error!(
                                sqlstate::INTERNAL_ERROR,
                                "cannot add a node to an allTheSame inner tuple"
                            ));
                        }
                        Choose::Match { node, .. } => *node = self.random_node(n_nodes),
                        Choose::Split { .. } => {}
                    }
                }
                match out {
                    Choose::Match {
                        node,
                        level_add,
                        rest,
                    } => {
                        // spgMatchNodeAction
                        if let Some(par) = parent
                            && par.blkno != current.blkno
                        {
                            self.set_last_used(par.blkno)?;
                        }
                        let Some(&(at, _)) = inner_nodes(&inner).get(node) else {
                            return Err(error!(
                                sqlstate::INTERNAL_ERROR,
                                "failed to find requested node %d in SPGiST inner tuple",
                                node as i32
                            ));
                        };
                        parent = Some(Desc { node, ..current });
                        (current.blkno, current.offnum) =
                            node_link(&inner[at..]).unwrap_or((INVALID_BLOCK, 0));
                        level += level_add;
                        if !is_null {
                            leaf_vals[0] = Some(rest);
                            leaf_size = leaf_tuple_size(ix, &leaf_vals)? + ITEMID;
                        }
                        if leaf_size > PAGE_CAPACITY {
                            let mut ok = false;
                            if ix.config.long_values_ok && !is_null {
                                if leaf_size < best_leaf_size {
                                    ok = true;
                                    best_leaf_size = leaf_size;
                                    no_progress = 0;
                                } else {
                                    no_progress += 1;
                                    ok = no_progress < 10;
                                }
                            }
                            if !ok {
                                return Err(too_big(ix, leaf_size));
                            }
                        }
                        continue 'outer;
                    }
                    Choose::AddNode { label, node } => {
                        if labels.is_none() {
                            return Err(error!(
                                sqlstate::INTERNAL_ERROR,
                                "cannot add a node to an inner tuple without node labels"
                            ));
                        }
                        self.add_node_action(&inner, &mut current, parent.as_ref(), node, &label)?;
                    }
                    Choose::Split {
                        prefix_prefix,
                        prefix_labels,
                        prefix_nnodes,
                        child_node,
                        postfix_prefix,
                    } => {
                        self.split_node_action(
                            &inner,
                            &current,
                            prefix_prefix.as_ref(),
                            prefix_labels.as_deref(),
                            prefix_nnodes,
                            child_node,
                            postfix_prefix.as_ref(),
                        )?;
                    }
                }
            }
        }
        if current.blkno != INVALID_BLOCK {
            self.set_last_used(current.blkno)?;
        }
        if let Some(par) = parent
            && par.blkno != current.blkno
        {
            self.set_last_used(par.blkno)?;
        }
        self.release_except(None)?;
        Ok(true)
    }
}

/// `checkAllTheSame`: (allTheSame, includeNew); an all-same split gets 8
/// equivalent nodes.
fn check_all_the_same(out: &mut PickSplit, too_big: bool) -> (bool, bool) {
    let n = out.map.len();
    if n <= 1 {
        return (false, true);
    }
    let limit = if too_big { n - 1 } else { n };
    let the = out.map[0];
    if out.map[1..limit].iter().any(|&m| m != the) {
        return (false, true);
    }
    let include_new = !(too_big && out.map[n - 1] != the);
    out.n_nodes = 8;
    for (i, m) in out.map.iter_mut().enumerate() {
        *m = i % 8;
    }
    if let Some(l) = &out.labels {
        out.labels = Some(vec![l[the].clone(); 8]);
    }
    (true, include_new)
}

/// `addNode`: `tuple` with a new node labeled `label` at `offset`.
fn add_node(ix: &SpgIndex, tuple: &[u8], label: &Datum, offset: usize) -> Result<Vec<u8>> {
    let mut nodes: Vec<Vec<u8>> = inner_nodes(tuple)
        .into_iter()
        .map(|(at, sz)| tuple[at..at + sz].to_vec())
        .collect();
    if offset > nodes.len() {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "invalid offset for adding node to SPGiST inner tuple"
        ));
    }
    nodes.insert(offset, form_node(ix, Some(label)));
    form_inner(ix, inner_prefix(ix, tuple)?.as_ref(), &nodes)
}

fn rel<'a>(pool: &'a mut Pool, c: &'a Cluster, ix: &'a SpgIndex, fork: Fork, xid: u32) -> Rel<'a> {
    let mut r = Rel::new(pool, c, ix, fork);
    r.xid = xid;
    r
}

/// `spgbuildempty`: the init fork of an unlogged index (or a TRUNCATEd
/// index's new main fork).
pub fn build_empty(c: &Cluster, loc: RelFileLocator, fork: Fork) -> Result<()> {
    let mut pool = c.buffers.write(&c.io);
    pool.extend(&c.smgr, loc, fork, init_meta)?;
    pool.extend(&c.smgr, loc, fork, |p| init_page(p, SPGIST_LEAF))?;
    pool.extend(&c.smgr, loc, fork, |p| {
        init_page(p, SPGIST_LEAF | SPGIST_NULLS)
    })?;
    Ok(())
}

fn init(r: &mut Rel, have: u32) -> Result<()> {
    for _ in have..3 {
        r.new_buffer()?;
    }
    let mut pages = [new_page(), new_page(), new_page()];
    let [m, root, nulls] = &mut pages;
    init_pages(&mut m[..], &mut root[..], &mut nulls[..]);
    for (blk, p) in pages.iter().enumerate() {
        r.page(blk as u32)?.copy_from_slice(&p[..]);
    }
    r.commit(None)
}

/// `spgbuild`: an index of `rows` (heap TID, index columns) in heap
/// order; returns the number of index tuples. The pages are logged whole
/// when done.
pub fn build(x: &Transaction, ix: &SpgIndex, rows: Vec<(Tid, Vec<Option<Datum>>)>) -> Result<f64> {
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    // log_newpage_range(page_std): stale bytes in free space aren't logged
    pool.standard_pages(ix.loc);
    // a REINDEXed or TRUNCATEd index's new file has build_empty's pages
    let have = pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
    if have != 0 && have != 3 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "index \"%s\" already contains data", &ix.name
        ));
    }
    let mut r = rel(&mut pool, c, ix, Fork::Main, x.xid_if_any().unwrap_or(0));
    r.is_build = true;
    init(&mut r, have)?;
    r.load_cache()?;
    let n = rows.len() as f64;
    for (tid, values) in rows {
        // a build locks nothing, so never starts over
        r.doinsert(tid, &values)?;
    }
    r.update_meta()?;
    Ok(n)
}

/// `spginsert`.
pub fn insert(x: &Transaction, ix: &SpgIndex, values: &[Option<Datum>], tid: Tid) -> Result<()> {
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    let mut r = rel(&mut pool, c, ix, Fork::Main, x.xid_if_any().unwrap_or(0));
    loop {
        r.load_cache()?;
        if r.doinsert(tid, values)? {
            break;
        }
        std::thread::yield_now();
    }
    r.update_meta()
}
