//! BRIN glue between the catalogs and `storage::brin`: an index's state
//! (brin.c `brin_build_desc`), the opclass support functions run through
//! the opfamily's operators and support procs (brin_minmax.c,
//! brin_inclusion.c), and brin.c's build, insert, summarization,
//! desummarization, bitmap scan and VACUUM cleanup.

use crate::exec::ExecCx;
use crate::exec::expr::{ExprState, Layout, compile};
use crate::exec::funcs::{FnCx, Native};
use crate::gistutil::ScanQuals;
use crate::nodes::{Expr, FuncExpr, IndexScanSpec, Loc, OpExpr, OpKind};
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use storage::brin::{self, BrinIndex, MemTuple, Values};
use storage::gist::scan::KeyTest;
use storage::{Attr, Oid, Tid};
use types::Datum;

pub(crate) use storage::brin::BRIN_AM_OID;

// support procs (brin_internal.h, brin_inclusion.c)
const PROCNUM_OPCINFO: i16 = 1;
const PROCNUM_HASH: i16 = 11;
const PROCNUM_DISTANCE: i16 = 11;
const INCL_MERGE: i16 = 11;
const INCL_MERGEABLE: i16 = 12;
const INCL_CONTAINS: i16 = 13;
const INCL_EMPTY: i16 = 14;

// btree and R-tree strategies (stratnum.h)
const BT_LT: i16 = 1;
const BT_LE: i16 = 2;
const BT_EQ: i16 = 3;
const BT_GE: i16 = 4;
const BT_GT: i16 = 5;
const RT_LEFT: i16 = 1;
const RT_OVERLEFT: i16 = 2;
const RT_OVERLAP: i16 = 3;
const RT_OVERRIGHT: i16 = 4;
const RT_RIGHT: i16 = 5;
const RT_SAME: i16 = 6;
const RT_CONTAINS: i16 = 7;
const RT_CONTAINED_BY: i16 = 8;
const RT_OVERBELOW: i16 = 9;
const RT_BELOW: i16 = 10;
const RT_ABOVE: i16 = 11;
const RT_OVERABOVE: i16 = 12;
const RT_ADJACENT: i16 = 17;
const RT_CONTAINS_ELEM: i16 = 16;
const RT_LESS: i16 = 20;
const RT_LESS_EQUAL: i16 = 21;
const RT_EQUAL: i16 = 18;
const RT_GREATER_EQUAL: i16 = 23;
const RT_GREATER: i16 = 22;
const RT_SUB: i16 = 24;
const RT_SUB_EQUAL: i16 = 25;
const RT_SUPER: i16 = 26;
const RT_SUPER_EQUAL: i16 = 27;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Minmax,
    Inclusion,
    Bloom,
    Multi,
    /// An extension's ([`Col::ext`]).
    Ext,
}

/// One index column's opclass (`BrinOpcInfo` + its cached procs).
struct Col {
    kind: Kind,
    /// [`Kind::Ext`]'s opclass.
    ext: Option<std::sync::Arc<dyn ext::brin::BrinOpclass>>,
    fam: Oid,
    opcintype: Oid,
    /// The index attribute's type (`opckeytype`, maybe polymorphic).
    typ: Oid,
    /// The type of values given to the opclass (the indexed column's).
    input: Oid,
    coll: Oid,
    /// The index column's type attribute (minmax-multi serializes values).
    attr: Attr,
    ppr: u32,
    /// Bloom: `n_distinct_per_range`, `false_positive_rate` (0: default).
    nd: f64,
    fpr: f64,
    /// Minmax-multi `values_per_range`.
    vpr: usize,
    /// Compiled `a op b` / `proc(a, b)` calls: (proc?, left, right, num).
    calls: RefCell<HashMap<CallKey, Option<Rc<ExprState>>>>,
}

type CallKey = (bool, Oid, Oid, i16);

/// `BrinDesc`.
pub(crate) struct BrinDesc {
    pub ix: BrinIndex,
    pub index: Oid,
    /// Reloption `pages_per_range` (the metapage has the one in use).
    pub ppr: u32,
    cols: Vec<Col>,
    /// Per column, the stored values' types (`oi_typcache`).
    stored: Vec<Vec<Attr>>,
    /// The encoding text summaries are stored in (P1-350d).
    enc: &'static str,
}

impl BrinDesc {
    /// The stored values' types per column (`oi_typcache`).
    pub(crate) fn stored(&self) -> &[Vec<Attr>] {
        &self.stored
    }
}

fn unsupported(name: &str) -> errors::PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "brin operator class \"%s\" is not supported yet", name
    )
}

/// The `pages_per_range` reloption of an index's `reloptions`.
pub(crate) fn pages_per_range(opts: Option<&Vec<String>>) -> u32 {
    opts.into_iter()
        .flatten()
        .find_map(|o| o.strip_prefix("pages_per_range=")?.parse().ok())
        .unwrap_or(brin::DEFAULT_PAGES_PER_RANGE)
}

/// `brin_build_desc` for index `index`.
pub(crate) fn brin_index(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    index: Oid,
) -> Result<BrinDesc> {
    let rel = cat.rel(index).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for relation %u", index
        )
    })?;
    let ind = cat.index(index).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for index %u", index
        )
    })?;
    let exprs: Vec<Expr> = match &ind.indexprs {
        Some(s) => crate::nodes::read::string_to_list(s)?,
        None => Vec::new(),
    };
    let mut exprs = exprs.iter();
    let atts = cat.columns(index);
    let mut cols = Vec::new();
    let mut stored = Vec::new();
    for i in 0..ind.indnkeyatts as usize {
        let o = cat
            .opclass(ind.indclass[i])
            .ok_or_else(|| unsupported(""))?;
        let p = cat
            .amproc(o.opcfamily, o.opcintype, o.opcintype, PROCNUM_OPCINFO)
            .and_then(|p| cat.proc(p.amproc))
            .ok_or_else(|| unsupported(&o.opcname))?;
        let a = atts.get(i).ok_or_else(|| unsupported(&o.opcname))?;
        // by the opcinfo function's symbol: a built-in's prosrc or an
        // extension's registered BRIN opclass
        use crate::plan::support::{Sym, sym};
        let mut ext = None;
        let kind = match sym(cat, p.oid) {
            Some(Sym::Internal("brin_minmax_opcinfo")) => Kind::Minmax,
            Some(Sym::Internal("brin_inclusion_opcinfo")) => Kind::Inclusion,
            Some(Sym::Internal("brin_bloom_opcinfo")) => Kind::Bloom,
            Some(Sym::Internal("brin_minmax_multi_opcinfo")) => Kind::Multi,
            Some(Sym::Ext(ext::Function::Brin(f))) => {
                let opts: Vec<String> = a.attoptions.iter().flatten().cloned().collect();
                let cx = crate::funccmds::ExtCx::new(None);
                ext = Some(ext::host::host_result(f(&cx, &opts))?);
                Kind::Ext
            }
            _ => return Err(unsupported(&o.opcname)),
        };
        let input = match ind.indkey[i] {
            0 => exprs.next().map_or(a.atttypid, Expr::typ),
            k => cat
                .columns(ind.indrelid)
                .get(k as usize - 1)
                .map_or(a.atttypid, |c| c.atttypid),
        };
        let attr = a.attr();
        let b = catalog::record::attr_of_type(cat, types::typoid::BOOL);
        let summary = |t| vec![catalog::record::attr_of_type(cat, t)];
        let opt = |n: &str| {
            let pre = format!("{n}=");
            (a.attoptions.iter().flatten())
                .find_map(|o| o.strip_prefix(&pre)?.trim().parse::<f64>().ok())
                .unwrap_or(0.0)
        };
        let ppr = pages_per_range(rel.reloptions.as_ref());
        let col_attr = attr.clone();
        stored.push(match kind {
            Kind::Minmax => vec![attr.clone(), attr],
            Kind::Inclusion => vec![attr, b.clone(), b],
            Kind::Bloom => summary(types::typoid::PG_BRIN_BLOOM_SUMMARY),
            Kind::Multi => summary(types::typoid::PG_BRIN_MINMAX_MULTI_SUMMARY),
            Kind::Ext => (ext.iter().flat_map(|e| e.stored_types(a.atttypid)))
                .map(|t| catalog::record::attr_of_type(cat, t))
                .collect(),
        });
        cols.push(Col {
            kind,
            ext,
            fam: o.opcfamily,
            opcintype: o.opcintype,
            typ: a.atttypid,
            input,
            coll: ind.indcollation.get(i).copied().unwrap_or(0),
            attr: col_attr,
            ppr,
            nd: match opt("n_distinct_per_range") {
                v if v != 0.0 => v,
                _ => types::brin::BLOOM_DEFAULT_NDISTINCT,
            },
            fpr: match opt("false_positive_rate") {
                v if v != 0.0 => v,
                _ => types::brin::BLOOM_DEFAULT_FPR,
            },
            vpr: match opt("values_per_range") {
                v if v != 0.0 => v as usize,
                _ => 32,
            },
            calls: RefCell::default(),
        });
    }
    Ok(BrinDesc {
        ix: BrinIndex {
            loc: cat.locator(c, index)?,
            name: rel.relname.clone(),
        },
        index,
        ppr: pages_per_range(rel.reloptions.as_ref()),
        cols,
        stored,
        enc: cat.encoding(),
    })
}

fn layout2() -> Layout {
    [((1, 1), 0), ((1, 2), 1)].into_iter().collect()
}

impl Col {
    /// The type a call's argument of declared type `t` gets.
    fn arg_type(&self, cat: &CatalogSnapshot, t: Oid) -> Oid {
        if cat.typ(t).is_some_and(|ty| ty.typtype == b'p') {
            self.input
        } else {
            t
        }
    }

    /// `strategy(left, right)` of the opfamily, or support proc `num`
    /// (`proc`); `None`: an optional proc the opclass doesn't have.
    fn call(
        &self,
        cx: &ExecCx,
        proc: bool,
        right: Oid,
        num: i16,
        missing_ok: bool,
    ) -> Result<Option<Rc<ExprState>>> {
        let key = (proc, self.typ, right, num);
        if let Some(e) = self.calls.borrow().get(&key) {
            return Ok(e.clone());
        }
        let cat = cx.io.cat;
        let e = if proc {
            match cat.amproc(self.fam, self.opcintype, self.opcintype, num) {
                None if missing_ok => None,
                None => {
                    return Err(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "invalid opclass definition"
                    ));
                }
                Some(ap) => {
                    let p = cat.proc(ap.amproc).ok_or_else(|| {
                        error!(
                            sqlstate::INTERNAL_ERROR,
                            "cache lookup failed for function %u", ap.amproc
                        )
                    })?;
                    let args = (p.proargtypes.iter().enumerate())
                        .map(|(i, &t)| {
                            crate::analyze::var(
                                1,
                                i as i16 + 1,
                                self.arg_type(cat, t),
                                -1,
                                self.coll,
                            )
                        })
                        .collect();
                    let rt = self.arg_type(cat, p.prorettype);
                    Some(Expr::Func(FuncExpr {
                        syn: Default::default(),
                        funcid: ap.amproc,
                        funcresulttype: rt,
                        funcretset: false,
                        funcvariadic: false,
                        funcformat: Default::default(),
                        funccollid: 0,
                        inputcollid: self.coll,
                        args,
                        location: Loc(-1),
                    }))
                }
            }
        } else {
            let a = cat.amop(self.fam, self.typ, right, num).ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "missing operator %d(%u,%u) in opfamily %u",
                    num as i32,
                    self.typ,
                    right,
                    self.fam
                )
            })?;
            let o = cat.oper(a.amopopr).ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for operator %u", a.amopopr
                )
            })?;
            Some(Expr::Op(OpExpr {
                kind: OpKind::Op,
                opno: a.amopopr,
                opfuncid: o.oprcode,
                opresulttype: types::typoid::BOOL,
                opretset: false,
                opcollid: 0,
                inputcollid: self.coll,
                args: vec![
                    crate::analyze::var(1, 1, self.arg_type(cat, self.typ), -1, self.coll),
                    crate::analyze::var(1, 2, self.arg_type(cat, right), -1, self.coll),
                ],
                location: Loc(-1),
            }))
        };
        let st = match e {
            Some(e) => Some(Rc::new(compile(cat, &e, &layout2())?)),
            None => None,
        };
        self.calls.borrow_mut().insert(key, st.clone());
        Ok(st)
    }

    fn eval(st: &ExprState, cx: &ExecCx, args: &[&Datum]) -> Result<Option<Datum>> {
        let row: Vec<Option<Datum>> = args.iter().map(|d| Some((*d).clone())).collect();
        st.eval(&row, cx, None)
    }

    /// `a op b` by strategy (`subtype`: b's type).
    fn op(&self, cx: &ExecCx, subtype: Oid, strategy: i16, a: &Datum, b: &Datum) -> Result<bool> {
        let st = self.call(cx, false, subtype, strategy, false)?.unwrap();
        Ok(Self::eval(&st, cx, &[a, b])?.is_some_and(|d| d.as_bool()))
    }

    /// Support proc `num` on `args`; `None` if the opclass has none.
    fn proc(&self, cx: &ExecCx, num: i16, args: &[&Datum]) -> Result<Option<Option<Datum>>> {
        match self.call(cx, true, self.opcintype, num, num != INCL_MERGE)? {
            None => Ok(None),
            Some(st) => Ok(Some(Self::eval(&st, cx, args)?)),
        }
    }

    fn proc_bool(&self, cx: &ExecCx, num: i16, args: &[&Datum]) -> Result<Option<bool>> {
        Ok(self
            .proc(cx, num, args)?
            .map(|v| v.is_some_and(|d| d.as_bool())))
    }

    /// The bloom opclass's hash of `v` (support proc 11).
    fn hash(&self, cx: &ExecCx, v: &Datum) -> Result<u32> {
        match self.proc(cx, PROCNUM_HASH, &[v])? {
            Some(Some(d)) => Ok(d.as_i32() as u32),
            _ => Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "invalid opclass definition"
            )),
        }
    }

    /// The summary of a minmax-multi column, read back from its tuple.
    fn read_ranges(&self, col: &Values) -> (types::brin::Ranges, u32) {
        let b = col.values[0].as_bytes();
        let stored_max = i32::from_le_bytes(b[12..16].try_into().unwrap()) as usize;
        types::brin::range_deserialize(stored_max, b, self.attr.len, self.attr.byval)
    }

    fn ext(&self) -> &dyn ext::brin::BrinOpclass {
        self.ext.as_deref().expect("an extension's BRIN opclass")
    }

    /// The opclass's `add_value`.
    fn add_value(&self, cx: &ExecCx, col: &mut Values, v: &Datum) -> Result<bool> {
        match self.kind {
            Kind::Ext => {
                let mut s = (!col.allnulls).then(|| ext::host::datums(&col.values));
                let changed =
                    ext::host::host_result(self.ext().add_value(&mut s, &ext::host::datum(v)))?;
                if let Some(s) = s {
                    col.values = s.into_iter().map(ext::host::host_datum).collect();
                    col.allnulls = false;
                }
                Ok(changed)
            }
            // brin_minmax_add_value
            Kind::Minmax => {
                if col.allnulls {
                    col.values = vec![v.clone(), v.clone()];
                    col.allnulls = false;
                    return Ok(true);
                }
                let mut updated = false;
                if self.op(cx, self.typ, BT_LT, v, &col.values[0])? {
                    col.values[0] = v.clone();
                    updated = true;
                }
                if self.op(cx, self.typ, BT_GT, v, &col.values[1])? {
                    col.values[1] = v.clone();
                    updated = true;
                }
                Ok(updated)
            }
            // brin_bloom_add_value
            Kind::Bloom => {
                let mut updated = false;
                if col.allnulls {
                    let nd = types::brin::bloom_ndistinct(self.nd, self.ppr);
                    col.values = vec![Datum::from_bytes(types::brin::bloom_init(nd, self.fpr)?)];
                    col.allnulls = false;
                    updated = true;
                }
                let h = self.hash(cx, v)?;
                let mut f = col.values[0].as_bytes().to_vec();
                if types::brin::bloom_add(&mut f, h) {
                    col.values[0] = Datum::from_bytes(f);
                    updated = true;
                }
                Ok(updated)
            }
            // brin_minmax_multi_add_value
            Kind::Multi => {
                let mut modified = false;
                if col.allnulls {
                    col.mem = Some(crate::brinmulti::new_ranges(self.vpr, self.ppr));
                    col.allnulls = false;
                    modified = true;
                } else if col.mem.is_none() {
                    let (mut r, _) = self.read_ranges(col);
                    r.maxvalues = crate::brinmulti::buffer_size(r.maxvalues, self.ppr);
                    col.mem = Some(r);
                }
                let ops = ColOps { col: self, cx };
                modified |= crate::brinmulti::add_value(&ops, col.mem.as_mut().unwrap(), v)?;
                Ok(modified)
            }
            // brin_inclusion_add_value
            Kind::Inclusion => {
                let mut new = false;
                if col.allnulls {
                    col.values = vec![v.clone(), Datum::from_bool(false), Datum::from_bool(false)];
                    col.allnulls = false;
                    new = true;
                }
                if col.values[1].as_bool() {
                    return Ok(false);
                }
                if self.proc_bool(cx, INCL_EMPTY, &[v])? == Some(true) {
                    if !col.values[2].as_bool() {
                        col.values[2] = Datum::from_bool(true);
                        return Ok(true);
                    }
                    return Ok(false);
                }
                if new {
                    return Ok(true);
                }
                if self.proc_bool(cx, INCL_CONTAINS, &[&col.values[0], v])? == Some(true) {
                    return Ok(false);
                }
                if self.proc_bool(cx, INCL_MERGEABLE, &[&col.values[0], v])? == Some(false) {
                    col.values[1] = Datum::from_bool(true);
                    return Ok(true);
                }
                let m = self.proc(cx, INCL_MERGE, &[&col.values[0], v])?.flatten();
                col.values[0] = m.ok_or_else(|| {
                    error!(
                        sqlstate::INTERNAL_ERROR,
                        "BRIN merge function returned NULL"
                    )
                })?;
                Ok(true)
            }
        }
    }

    /// The opclass's `consistent` for one key.
    fn consistent(
        &self,
        cx: &ExecCx,
        col: &Values,
        strategy: i16,
        subtype: Oid,
        q: &Datum,
    ) -> Result<bool> {
        let v = &col.values;
        match self.kind {
            Kind::Ext => ext::host::host_result(self.ext().consistent(
                &ext::host::datums(v),
                strategy as u16,
                subtype,
                &ext::host::datum(q),
            )),
            // brin_minmax_consistent
            Kind::Minmax => match strategy {
                BT_LT | BT_LE => self.op(cx, subtype, strategy, &v[0], q),
                BT_EQ => Ok(self.op(cx, subtype, BT_LE, &v[0], q)?
                    && self.op(cx, subtype, BT_GE, &v[1], q)?),
                BT_GE | BT_GT => self.op(cx, subtype, strategy, &v[1], q),
                _ => Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "invalid strategy number %d", strategy as i32
                )),
            },
            // brin_bloom_consistent (one key)
            Kind::Bloom => match strategy {
                1 => Ok(types::brin::bloom_contains(
                    v[0].as_bytes(),
                    self.hash(cx, q)?,
                )),
                _ => Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "invalid strategy number %d", strategy as i32
                )),
            },
            Kind::Multi => unreachable!("minmax-multi checks all keys at once"),
            // brin_inclusion_consistent
            Kind::Inclusion => {
                if v[1].as_bool() {
                    return Ok(true);
                }
                let u = &v[0];
                let empty = v[2].as_bool();
                let op = |s: i16| self.op(cx, subtype, s, u, q);
                Ok(match strategy {
                    RT_LEFT => !op(RT_OVERRIGHT)?,
                    RT_OVERLEFT => !op(RT_RIGHT)?,
                    RT_OVERRIGHT => !op(RT_LEFT)?,
                    RT_RIGHT => !op(RT_OVERLEFT)?,
                    RT_BELOW => !op(RT_OVERABOVE)?,
                    RT_OVERBELOW => !op(RT_ABOVE)?,
                    RT_OVERABOVE => !op(RT_BELOW)?,
                    RT_ABOVE => !op(RT_OVERBELOW)?,
                    RT_OVERLAP | RT_CONTAINS | RT_CONTAINS_ELEM | RT_SUB | RT_SUB_EQUAL => {
                        op(strategy)?
                    }
                    RT_CONTAINED_BY | RT_SUPER | RT_SUPER_EQUAL => op(RT_OVERLAP)? || empty,
                    RT_ADJACENT => op(RT_OVERLAP)? || op(RT_ADJACENT)?,
                    RT_LESS | RT_LESS_EQUAL => !op(RT_RIGHT)? || empty,
                    RT_SAME | RT_EQUAL => op(RT_CONTAINS)? || empty,
                    RT_GREATER_EQUAL => !op(RT_LEFT)? || empty,
                    RT_GREATER => !op(RT_LEFT)?,
                    _ => {
                        return Err(error!(
                            sqlstate::INTERNAL_ERROR,
                            "invalid strategy number %d", strategy as i32
                        ));
                    }
                })
            }
        }
    }

    /// The opclass's `union`: fold `b` into `a` (neither all nulls).
    fn union(&self, cx: &ExecCx, a: &mut Values, b: &Values) -> Result<()> {
        match self.kind {
            Kind::Ext => {
                let mut s = ext::host::datums(&a.values);
                ext::host::host_result(self.ext().union(&mut s, &ext::host::datums(&b.values)))?;
                a.values = s.into_iter().map(ext::host::host_datum).collect();
            }
            // brin_minmax_union
            Kind::Minmax => {
                if self.op(cx, self.typ, BT_LT, &b.values[0], &a.values[0])? {
                    a.values[0] = b.values[0].clone();
                }
                if self.op(cx, self.typ, BT_GT, &b.values[1], &a.values[1])? {
                    a.values[1] = b.values[1].clone();
                }
            }
            // brin_bloom_union
            Kind::Bloom => {
                let mut f = a.values[0].as_bytes().to_vec();
                types::brin::bloom_union(&mut f, b.values[0].as_bytes());
                a.values[0] = Datum::from_bytes(f);
            }
            // brin_minmax_multi_union
            Kind::Multi => {
                let (mut ra, typid) = self.read_ranges(a);
                let (rb, _) = self.read_ranges(b);
                let ops = ColOps { col: self, cx };
                crate::brinmulti::union(&ops, &mut ra, &rb)?;
                a.values[0] = Datum::from_bytes(types::brin::range_serialize(
                    &ra,
                    typid,
                    self.attr.len,
                    self.attr.byval,
                ));
                a.mem = None;
            }
            // brin_inclusion_union
            Kind::Inclusion => {
                if !a.values[2].as_bool() && b.values[2].as_bool() {
                    a.values[2] = Datum::from_bool(true);
                }
                if a.values[1].as_bool() {
                    return Ok(());
                }
                if b.values[1].as_bool() {
                    a.values[1] = Datum::from_bool(true);
                    return Ok(());
                }
                if self.proc_bool(cx, INCL_MERGEABLE, &[&a.values[0], &b.values[0]])? == Some(false)
                {
                    a.values[1] = Datum::from_bool(true);
                    return Ok(());
                }
                let m = self
                    .proc(cx, INCL_MERGE, &[&a.values[0], &b.values[0]])?
                    .flatten();
                a.values[0] = m.ok_or_else(|| {
                    error!(
                        sqlstate::INTERNAL_ERROR,
                        "BRIN merge function returned NULL"
                    )
                })?;
            }
        }
        Ok(())
    }
}

/// The column's operators for minmax-multi's range buffer.
struct ColOps<'a, 'c> {
    col: &'a Col,
    cx: &'a ExecCx<'c>,
}

impl crate::brinmulti::Ops for ColOps<'_, '_> {
    fn lt(&self, a: &Datum, b: &Datum) -> Result<bool> {
        self.col.op(self.cx, self.col.typ, BT_LT, a, b)
    }
    fn gt(&self, a: &Datum, b: &Datum) -> Result<bool> {
        self.col.op(self.cx, self.col.typ, BT_GT, a, b)
    }
    fn eq(&self, a: &Datum, b: &Datum) -> Result<bool> {
        self.col.op(self.cx, self.col.typ, BT_EQ, a, b)
    }
    fn dist(&self, a: &Datum, b: &Datum) -> Result<f64> {
        match self.col.proc(self.cx, PROCNUM_DISTANCE, &[a, b])? {
            Some(Some(d)) => Ok(d.as_f64()),
            _ => Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "invalid opclass definition"
            )),
        }
    }
}

impl Col {
    /// The opclass's `consistent` for all of a column's keys (strategy,
    /// subtype, argument): minmax-multi needs them at once.
    fn consistent_all(
        &self,
        cx: &ExecCx,
        col: &Values,
        keys: &[(i16, Oid, &Datum)],
    ) -> Result<bool> {
        if self.kind == Kind::Multi {
            let (r, _) = self.read_ranges(col);
            return crate::brinmulti::consistent(&r, keys, &mut |s, sub, a, b| {
                self.op(cx, sub, s, a, b)
            });
        }
        for &(s, sub, q) in keys {
            if !self.consistent(cx, col, s, sub, q)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl BrinDesc {
    pub fn natts(&self) -> usize {
        self.cols.len()
    }

    fn form(&self, cx: &ExecCx, blk: u32, mt: &mut MemTuple) -> Result<Vec<u8>> {
        // bv_serialize
        for (col, c) in self.cols.iter().zip(&mut mt.cols) {
            if let (Kind::Multi, Some(r), false) = (col.kind, c.mem.as_mut(), c.allnulls) {
                let ops = ColOps { col, cx };
                c.values = vec![crate::brinmulti::serialize(
                    &ops,
                    r,
                    col.typ,
                    col.attr.len,
                    col.attr.byval,
                )?];
            }
        }
        brin::form_tuple(
            &self.stored,
            blk,
            mt,
            cx.xact.default_toast_compression(),
            self.enc,
        )
    }

    pub(crate) fn deform(&self, t: &[u8]) -> Result<MemTuple> {
        brin::deform_tuple(&self.stored, t, self.enc)
    }

    /// `add_values_to_range`: whether the summary changed.
    fn add_values(&self, cx: &ExecCx, mt: &mut MemTuple, values: &[Option<Datum>]) -> Result<bool> {
        let mut modified = mt.empty_range;
        for (k, col) in self.cols.iter().enumerate() {
            let bval = &mut mt.cols[k];
            let has_nulls = !mt.empty_range && (bval.hasnulls || bval.allnulls);
            let Some(v) = values.get(k).cloned().flatten() else {
                if !bval.hasnulls {
                    bval.hasnulls = true;
                    modified = true;
                }
                continue;
            };
            modified |= col.add_value(cx, bval, &v)?;
            if has_nulls && !(bval.hasnulls || bval.allnulls) {
                bval.hasnulls = true;
            }
        }
        mt.empty_range = false;
        Ok(modified)
    }

    /// `union_tuples`: fold tuple `b` into `a`.
    fn union_tuples(&self, cx: &ExecCx, a: &mut MemTuple, b: &[u8]) -> Result<()> {
        let db = self.deform(b)?;
        if db.empty_range {
            return Ok(());
        }
        if a.empty_range {
            a.cols = db.cols;
            a.empty_range = false;
            return Ok(());
        }
        for (k, col) in self.cols.iter().enumerate() {
            let (ca, cb) = (&mut a.cols[k], &db.cols[k]);
            if !ca.allnulls && (cb.hasnulls || cb.allnulls) {
                ca.hasnulls = true;
            }
            if cb.allnulls {
                continue;
            }
            if ca.allnulls {
                ca.allnulls = false;
                ca.hasnulls = true;
                ca.values = cb.values.clone();
                continue;
            }
            col.union(cx, ca, cb)?;
        }
        Ok(())
    }

    /// `brinbuild` over `rows` (heap order) of a table of `nblocks`
    /// pages; returns the index tuples made.
    pub fn build(
        &self,
        cx: &ExecCx,
        rows: Vec<(Tid, Vec<Option<Datum>>)>,
        nblocks: u32,
    ) -> Result<f64> {
        let x = cx.xact;
        let ppr = self.ppr;
        brin::create(x, &self.ix, ppr)?;
        let mut cur = 0u32;
        let mut mt = MemTuple::new(self.natts());
        let mut n = 0.0;
        for (tid, values) in rows {
            while tid.0 > cur + (ppr - 1) {
                brin::insert_tuple(x, &self.ix, cur, &self.form(cx, cur, &mut mt)?)?;
                n += 1.0;
                cur += ppr;
                mt = MemTuple::new(self.natts());
            }
            self.add_values(cx, &mut mt, &values)?;
        }
        brin::insert_tuple(x, &self.ix, cur, &self.form(cx, cur, &mut mt)?)?;
        n += 1.0;
        // brin_fill_empty_ranges
        let last = if nblocks > 0 {
            (nblocks - 1) / ppr * ppr
        } else {
            0
        };
        let empty = self.form(cx, 0, &mut MemTuple::new(self.natts()))?;
        let mut blk = cur as u64 + ppr as u64;
        while blk < last as u64 + ppr as u64 {
            let mut t = empty.clone();
            t[0..4].copy_from_slice(&(blk as u32).to_le_bytes());
            brin::insert_tuple(x, &self.ix, blk as u32, &t)?;
            blk += ppr as u64;
        }
        brin::finish_build(cx.cluster, &self.ix)?;
        Ok(n)
    }

    /// `brininsert`.
    pub fn insert(&self, cx: &ExecCx, values: &[Option<Datum>], tid: Tid) -> Result<()> {
        let ppr = brin::pages_per_range(cx.cluster, &self.ix)?;
        let heap_blk = tid.0 / ppr * ppr;
        // ponytail: autosummarize's work item request is dropped (no
        // autovacuum work items); VACUUM summarizes.
        loop {
            let Some((at, t)) = brin::get_tuple(cx.cluster, &self.ix, heap_blk)? else {
                return Ok(());
            };
            let mut mt = self.deform(&t)?;
            if !self.add_values(cx, &mut mt, values)? {
                return Ok(());
            }
            let new = self.form(cx, heap_blk, &mut mt)?;
            if brin::update_tuple(cx.xact, &self.ix, heap_blk, at, &t, &new)? {
                return Ok(());
            }
        }
    }

    /// `brinsummarize`: summarize the unsummarized ranges (all, or the
    /// one holding `range`); returns (summarized, already there).
    pub fn summarize(&self, cx: &ExecCx, range: u32, include_partial: bool) -> Result<(f64, f64)> {
        let c = cx.cluster;
        let cat = cx.io.cat;
        let heap = cat.index(self.index).map_or(0, |i| i.indrelid);
        let heap_loc = cat.locator(c, heap)?;
        let ppr = brin::pages_per_range(c, &self.ix)?;
        let mut nblocks = c.nblocks(heap_loc)?;
        let mut start = 0;
        if range != brin::ALL_BLOCKRANGES {
            start = range / ppr * ppr;
            nblocks = nblocks.min(start.saturating_add(ppr));
        }
        let (mut done, mut existing) = (0.0, 0.0);
        let mut rows: Option<HashMap<u32, Vec<Vec<Option<Datum>>>>> = None;
        let mut blk = start as u64;
        while blk < nblocks as u64 {
            let b = blk as u32;
            if !include_partial && blk + ppr as u64 > nblocks as u64 {
                break;
            }
            if brin::get_tuple(c, &self.ix, b)?.is_some() {
                existing += 1.0;
            } else {
                if rows.is_none() {
                    let mut m: HashMap<u32, Vec<_>> = HashMap::new();
                    for (tid, v) in crate::indexcmds::index_rows(cx, self.index, None)? {
                        m.entry(tid.0 / ppr * ppr).or_default().push(v);
                    }
                    rows = Some(m);
                }
                let range_rows = rows.as_ref().unwrap().get(&b);
                self.summarize_range(cx, b, range_rows.map_or(&[][..], |v| &v[..]))?;
                done += 1.0;
            }
            blk += ppr as u64;
        }
        Ok((done, existing))
    }

    /// `summarize_range`: a placeholder, then the range's summary.
    fn summarize_range(&self, cx: &ExecCx, blk: u32, rows: &[Vec<Option<Datum>>]) -> Result<()> {
        let x = cx.xact;
        let mut ph = brin::form_placeholder(self.natts(), blk);
        let mut at = brin::insert_tuple(x, &self.ix, blk, &ph)?;
        let mut mt = MemTuple::new(self.natts());
        for v in rows {
            self.add_values(cx, &mut mt, v)?;
        }
        loop {
            let new = self.form(cx, blk, &mut mt)?;
            if brin::update_tuple(x, &self.ix, blk, at, &ph, &new)? {
                return Ok(());
            }
            let Some((t, cur)) = brin::get_tuple(cx.cluster, &self.ix, blk)? else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "missing placeholder tuple"
                ));
            };
            self.union_tuples(cx, &mut mt, &cur)?;
            (at, ph) = (t, cur);
        }
    }

    /// `bringetbitmap`: the heap pages whose ranges may match.
    pub fn pages(&self, cx: &ExecCx, q: &ScanQuals) -> Result<Vec<u32>> {
        // no ampredlocks: SIREAD-lock the whole index (index_beginscan_internal)
        storage::predicate::lock_relation(cx.xact, &self.ix.loc);
        let c = cx.cluster;
        let cat = cx.io.cat;
        let heap = cat.index(self.index).map_or(0, |i| i.indrelid);
        let nblocks = c.nblocks(cat.locator(c, heap)?)?;
        let keys = q.keys(cx)?;
        let (ppr, ranges) = brin::ranges(c, &self.ix, nblocks)?;
        let mut out = Vec::new();
        for (i, t) in ranges.iter().enumerate() {
            let blk = i as u64 * ppr as u64;
            if let Some(t) = t
                && !self.range_matches(cx, t, keys.as_ref())?
            {
                continue;
            }
            let end = (blk + ppr as u64).min(nblocks as u64);
            out.extend((blk..end).map(|b| b as u32));
        }
        Ok(out)
    }

    fn range_matches(
        &self,
        cx: &ExecCx,
        t: &[u8],
        keys: Option<&(
            Vec<storage::gist::scan::ScanKey>,
            Vec<storage::gist::scan::OrderBy>,
        )>,
    ) -> Result<bool> {
        let mt = self.deform(t)?;
        if mt.placeholder {
            return Ok(true);
        }
        // a NULL comparison value (SK_ISNULL without a NULL test)
        let Some((keys, _)) = keys else {
            return Ok(false);
        };
        for (k, col) in self.cols.iter().enumerate() {
            let ks: Vec<_> = keys.iter().filter(|s| s.attno == k + 1).collect();
            if ks.is_empty() {
                continue;
            }
            if mt.empty_range {
                return Ok(false);
            }
            let bval = &mt.cols[k];
            // check_null_keys
            for s in &ks {
                match s.test {
                    KeyTest::IsNull if !bval.allnulls && !bval.hasnulls => return Ok(false),
                    KeyTest::IsNotNull if bval.allnulls => return Ok(false),
                    _ => {}
                }
            }
            let ops: Vec<_> = ks
                .iter()
                .filter_map(|s| match &s.test {
                    KeyTest::Op {
                        strategy,
                        subtype,
                        arg,
                    } => Some((*strategy as i16, *subtype, arg)),
                    _ => None,
                })
                .collect();
            if ops.is_empty() {
                continue;
            }
            if bval.allnulls {
                return Ok(false);
            }
            if !col.consistent_all(cx, bval, &ops)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// The planner's view of a BRIN index (`brinGetStats`): pages per range
/// and revmap pages; `None` if its opclasses aren't supported.
pub(crate) fn plan_stats(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    index: Oid,
) -> Option<(f64, f64)> {
    let d = brin_index(cat, c, index).ok()?;
    let (ppr, last) = brin::stats(c, &d.ix).ok()?;
    Some((ppr as f64, last as f64 - 1.0))
}

/// A BRIN bitmap index scan's index and keys.
pub(crate) struct BrinKeys {
    desc: BrinDesc,
    q: ScanQuals,
}

impl BrinKeys {
    pub fn new(cx: &ExecCx, spec: &IndexScanSpec) -> Result<BrinKeys> {
        Ok(BrinKeys {
            desc: brin_index(cx.io.cat, cx.cluster, spec.indexid)?,
            q: ScanQuals::new(cx, spec)?,
        })
    }

    /// The matching heap pages (all their tuples, rechecked).
    pub fn pages(&self, cx: &ExecCx) -> Result<Vec<u32>> {
        self.desc.pages(cx, &self.q)
    }
}

/// `brinvacuumcleanup` for the table's BRIN indexes: summarize the
/// ranges not summarized yet (whole ranges only).
pub(crate) fn vacuum_cleanup(
    ctx: &crate::QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
) -> Result<()> {
    let ecx = crate::copy::bare_cx(ctx);
    for i in cat
        .indexes_of(relid)
        .map(|i| i.indexrelid)
        .collect::<Vec<_>>()
    {
        if cat.rel_am(i) == BRIN_AM_OID {
            let d = brin_index(cat, ecx.cluster, i)?;
            brin::vacuum_scan(ecx.cluster, &d.ix)?;
            d.summarize(&ecx, brin::ALL_BLOCKRANGES, false)?;
            // the index's pg_class update invalidates its relcache entry
            ecx.cluster.forget_target_block(d.ix.loc);
        }
    }
    Ok(())
}

/// An `ExecCx` for a SQL-callable function's own work.
pub(crate) fn fn_cx<'a>(cx: &'a FnCx) -> Result<ExecCx<'a>> {
    let env = cx.io.env.ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "function needs a session but has none"
        )
    })?;
    let snapshot = env
        .snapshot
        .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "function needs a snapshot"))?;
    Ok(ExecCx {
        cluster: env.xact.cluster(),
        xact: env.xact,
        snapshot,
        xact_snapshot: false,
        read_only: env.read_only,
        io: crate::exec::typeio::IoCx {
            cat: cx.io.cat,
            sp: cx.io.sp,
            cfg: cx.io.cfg,
            dt: cx.io.dt,
            env: cx.io.env,
        },
        cancel: env.cancel,
        notices: Default::default(),
        params: Default::default(),
        ext_params: Vec::new(),
        root: std::ptr::null(),
        scan_read_only: false,
        epq: Default::default(),
        crosscheck: None,
        pscans: Default::default(),
        queues: Default::default(),
        cte_plans: &[],
        cte_params: &[],
        ctes: Vec::new(),
        worktables: Default::default(),
        instr: None,
        cte_after: Default::default(),
        cte_runs: Default::default(),
        select_after: Default::default(),
        modified_cols: Default::default(),
        direct_row: Default::default(),
        held: Default::default(),
        param_gen: Default::default(),
        subplans_cached: Default::default(),
        subplan_nodes: Default::default(),
        procs: Default::default(),
        fn_cache: Default::default(),
        initplans: Default::default(),
    })
}

/// The BRIN index behind a control function's `regclass` argument
/// (`index_open` + the BRIN check of brin.c); `None` if not valid.
fn control_index(cx: &ExecCx, oid: Oid) -> Result<Option<BrinDesc>> {
    let cat = cx.io.cat;
    let r = cat.rel(oid).ok_or_else(|| {
        error!(
            sqlstate::UNDEFINED_TABLE,
            "could not open relation with OID %u", oid
        )
    })?;
    if !matches!(r.relkind, b'i' | b'I') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not an index", &r.relname
        ));
    }
    if r.relkind != b'i' || cat.am_kind(r.relam) != BRIN_AM_OID {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not a BRIN index", &r.relname
        ));
    }
    // ponytail: no owner check (object_ownercheck): only non-owners differ
    if !cat.index(oid).is_some_and(|i| i.indisvalid) {
        return Ok(None);
    }
    brin_index(cat, cx.cluster, oid).map(Some)
}

fn block_arg(a: &Option<Datum>, max: i64) -> Result<u32> {
    let b = a.as_ref().map_or(0, |d| d.as_i64());
    if b > max || b < 0 {
        return Err(error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "block number out of range: %lld", b
        ));
    }
    Ok(b as u32)
}

fn oid_arg(a: &[Option<Datum>]) -> Oid {
    a[0].as_ref().map_or(0, |d| d.as_oid())
}

/// `brin_summarize_range` (`brin_summarize_new_values`: all ranges).
fn summarize_fn(cx: &FnCx, oid: Oid, blk: u32) -> Result<Option<Datum>> {
    let mut ecx = fn_cx(cx)?;
    let n = match control_index(&ecx, oid)? {
        Some(d) => {
            // brin_summarize_range: index expressions run as the table's
            // owner in a security-restricted operation
            // matches src/backend/access/brin/brin.c brin_summarize_range
            let owner = ecx
                .io
                .cat
                .index(oid)
                .and_then(|i| ecx.io.cat.rel(i.indrelid))
                .map(|r| r.relowner);
            let _restricted = ecx.io.env.map(|e| e.session.restricted());
            if let (Some(env), Some(owner)) = (ecx.io.env.as_mut(), owner) {
                env.role = owner;
                env.superuser = ecx.io.cat.is_superuser(owner);
            }
            d.summarize(&ecx, blk, true)?.0
        }
        None => 0.0,
    };
    Ok(Some(Datum::from_i32(n as i32)))
}

/// SQL-callable functions of brin.c.
pub(crate) fn native(prosrc: &str) -> Option<Native> {
    use Native::Scalar;
    Some(match prosrc {
        "brin_summarize_new_values" => {
            Scalar(|cx, a| summarize_fn(cx, oid_arg(a), brin::ALL_BLOCKRANGES))
        }
        "brin_summarize_range" => Scalar(|cx, a| {
            let blk = block_arg(&a[1], brin::ALL_BLOCKRANGES as i64)?;
            summarize_fn(cx, oid_arg(a), blk)
        }),
        "brin_desummarize_range" => Scalar(|cx, a| {
            let blk = block_arg(&a[1], 0xFFFF_FFFE)?;
            let ecx = fn_cx(cx)?;
            if let Some(d) = control_index(&ecx, oid_arg(a))? {
                while !brin::desummarize(ecx.xact, &d.ix, blk)? {}
            }
            Ok(Some(Datum::ByVal(0)))
        }),
        _ => return None,
    })
}
