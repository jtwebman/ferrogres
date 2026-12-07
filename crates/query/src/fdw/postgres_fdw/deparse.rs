//! Remote SQL for postgres_fdw (contrib/postgres_fdw/deparse.c and
//! shippable.c): which conditions can run remotely, and their text.
//!
//! The remote session runs with `search_path = pg_catalog`, so anything
//! outside pg_catalog is schema-qualified.

use crate::exec::typeio::{self, IoCx};
use crate::nodes::*;
use catalog::{CatalogSnapshot, SearchPath};
use parser::ast::{BoolExprType, CoercionForm, NullTestType};
use storage::{Oid, Transaction};
use types::typoid;

const DEFAULT_COLLATION: Oid = 100;
const PG_CATALOG: Oid = 11;

/// What a deparse is for: the foreign table, and how to look up options.
pub(crate) struct Ctx<'a> {
    pub cat: &'a CatalogSnapshot,
    pub xact: Option<&'a Transaction>,
    pub relid: Oid,
    /// The `extensions` server option.
    pub exts: &'a [Oid],
    /// Qualify columns with `r<n>` (joins); 0: no qualifier.
    pub qualify: usize,
    /// A join's base relations (range table index, table): a Var of one
    /// is `r<n>.col`, of another relation a parameter. Empty: a scan of
    /// `relid`.
    pub rels: &'a [(usize, Oid)],
    /// The relations deparsed as subqueries (`lower_subquery_rels`): their
    /// alias index and output columns (a Var of one is `s<n>.c<k>`).
    pub subqs: &'a [Subq],
    /// A grouping's: aggregates may run remotely (`IS_UPPER_REL`).
    pub upper: bool,
}

/// A relation deparsed as a subquery: its base relations, alias index
/// (`relation_index`) and the columns it returns.
pub(crate) struct Subq {
    pub relids: Vec<usize>,
    pub index: usize,
    pub cols: Vec<(usize, i16)>,
}

impl Ctx<'_> {
    /// A Var's table and the qualifier of its columns (`None`: another
    /// relation's).
    fn var_rel(&self, varno: usize) -> Option<(Oid, usize)> {
        if self.rels.is_empty() {
            return Some((self.relid, self.qualify));
        }
        self.rels
            .iter()
            .find(|r| r.0 == varno)
            .map(|&(rti, relid)| (relid, rti))
    }

    /// `is_shippable`.
    // matches contrib/postgres_fdw/shippable.c is_shippable
    fn shippable(&self, oid: Oid, class: Oid) -> bool {
        if oid < 10000 {
            return true;
        }
        if self.exts.is_empty() {
            return false;
        }
        self.xact.is_some_and(|x| {
            self.cat
                .extension_of_object(x, (class, oid, 0))
                .ok()
                .flatten()
                .is_some_and(|e| self.exts.contains(&e))
        })
    }
}

const PG_PROC: Oid = 1255;
const PG_OPERATOR: Oid = 2617;
const PG_TYPE: Oid = 1247;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Collate {
    None,
    Safe,
    Unsafe,
}

#[derive(Clone, Copy)]
struct Loc {
    collation: Oid,
    state: Collate,
}

const NONE: Loc = Loc {
    collation: 0,
    state: Collate::None,
};

/// `is_foreign_expr`: can `e` run on the remote server?
// matches contrib/postgres_fdw/deparse.c is_foreign_expr
pub(crate) fn is_foreign_expr(cx: &Ctx, e: &Expr) -> bool {
    let mut loc = NONE;
    if !walker(cx, e, &mut loc, None) || loc.state == Collate::Unsafe {
        return false;
    }
    !crate::indexcmds::is_mutable(cx.cat, e)
}

/// The collation state of a node with collation `c` over inputs `inner`.
fn derived(c: Oid, inner: &Loc) -> Collate {
    if c == 0 {
        Collate::None
    } else if inner.state == Collate::Safe && c == inner.collation {
        Collate::Safe
    } else if c == DEFAULT_COLLATION {
        Collate::None
    } else {
        Collate::Unsafe
    }
}

fn input_collation_ok(inputcollid: Oid, inner: &Loc) -> bool {
    inputcollid == 0 || (inner.state == Collate::Safe && inputcollid == inner.collation)
}

fn plain_collation(c: Oid) -> Collate {
    if c == 0 || c == DEFAULT_COLLATION {
        Collate::None
    } else {
        Collate::Unsafe
    }
}

/// An uncorrelated expression sublink (set up as an initplan by stock).
pub(crate) fn is_initplan(sp: &crate::nodes::SubPlan) -> bool {
    sp.sub_link_type == crate::nodes::SubLinkType::Expr
        && sp.par_params.is_empty()
        && sp.args.is_empty()
}

fn walk_all<'e>(
    cx: &Ctx,
    es: impl IntoIterator<Item = &'e Expr>,
    loc: &mut Loc,
    case: Option<&Loc>,
) -> bool {
    es.into_iter().all(|e| walker(cx, e, loc, case))
}

/// `foreign_expr_walker`.
// matches contrib/postgres_fdw/deparse.c foreign_expr_walker
fn walker(cx: &Ctx, e: &Expr, outer: &mut Loc, case: Option<&Loc>) -> bool {
    let mut inner = NONE;
    let (collation, state) = match e {
        Expr::Var(v) => {
            if v.varlevelsup == 0 {
                if v.varattno < 0 && v.varattno != -1 || cx.var_rel(v.varno).is_none() {
                    return false;
                }
                let c = v.varcollid;
                (c, if c != 0 { Collate::Safe } else { Collate::None })
            } else {
                (v.varcollid, plain_collation(v.varcollid))
            }
        }
        Expr::Const(c) => {
            if let Some(d) = &c.value {
                let class = match c.consttype {
                    24 | 2202 => Some(PG_PROC),
                    2203 | 2204 => Some(PG_OPERATOR),
                    2205 => Some(1259),
                    2206 => Some(PG_TYPE),
                    4191 => Some(3456),
                    4089 => Some(2615),
                    4096 => Some(1260),
                    _ => None,
                };
                if let Some(class) = class
                    && !cx.shippable(d.as_oid(), class)
                {
                    return false;
                }
                if matches!(c.consttype, 3734 | 3769) && d.as_oid() >= 16384 {
                    return false;
                }
            }
            (c.constcollid, plain_collation(c.constcollid))
        }
        Expr::Param(p) => (p.paramcollid, plain_collation(p.paramcollid)),
        // an initplan's output is a PARAM_EXEC to postgres_fdw
        Expr::SubPlan(sp) if is_initplan(sp) => (sp.collid, plain_collation(sp.collid)),
        Expr::SubscriptingRef(sr) => {
            if sr.refassgnexpr.is_some() {
                return false;
            }
            if !walk_all(cx, sr.refupperindexpr.iter().flatten(), &mut inner, case) {
                return false;
            }
            inner = NONE;
            if !walk_all(cx, sr.reflowerindexpr.iter().flatten(), &mut inner, case) {
                return false;
            }
            inner = NONE;
            if !walker(cx, &sr.refexpr, &mut inner, case) {
                return false;
            }
            (sr.refcollid, derived(sr.refcollid, &inner))
        }
        Expr::Func(f) => {
            if !cx.shippable(f.funcid, PG_PROC) || !walk_all(cx, &f.args, &mut inner, case) {
                return false;
            }
            if !input_collation_ok(f.inputcollid, &inner) {
                return false;
            }
            (f.funccollid, derived(f.funccollid, &inner))
        }
        Expr::Op(o) if o.kind != OpKind::NullIf => {
            if !cx.shippable(o.opno, PG_OPERATOR) || !walk_all(cx, &o.args, &mut inner, case) {
                return false;
            }
            if !input_collation_ok(o.inputcollid, &inner) {
                return false;
            }
            (o.opcollid, derived(o.opcollid, &inner))
        }
        Expr::ScalarArrayOp(o) => {
            if !cx.shippable(o.opno, PG_OPERATOR) || !walk_all(cx, &o.args, &mut inner, case) {
                return false;
            }
            if !input_collation_ok(o.inputcollid, &inner) {
                return false;
            }
            (0, Collate::None)
        }
        Expr::Relabel(r) => {
            if !walker(cx, &r.arg, &mut inner, case) {
                return false;
            }
            (r.resultcollid, derived(r.resultcollid, &inner))
        }
        Expr::ArrayCoerce(a) => {
            if !matches!(*a.elemexpr, Expr::Relabel(_) | Expr::CaseTest(_)) {
                return false;
            }
            if !walker(cx, &a.arg, &mut inner, case) {
                return false;
            }
            (a.resultcollid, derived(a.resultcollid, &inner))
        }
        Expr::Bool(b) => {
            if !walk_all(cx, &b.args, &mut inner, case) {
                return false;
            }
            (0, Collate::None)
        }
        Expr::NullTest(n) => {
            if !walker(cx, &n.arg, &mut inner, case) {
                return false;
            }
            (0, Collate::None)
        }
        Expr::Case(c) => {
            let mut arg = NONE;
            if let Some(a) = &c.arg
                && !walker(cx, a, &mut arg, case)
            {
                return false;
            }
            for w in &c.args {
                if c.arg.is_some() {
                    let Expr::Op(o) = &w.expr else {
                        return false;
                    };
                    if o.args.len() != 2
                        || !matches!(
                            crate::analyze::strip_implicit_coercions(&o.args[0]),
                            Expr::CaseTest(_)
                        )
                    {
                        return false;
                    }
                }
                let mut tmp = NONE;
                if !walker(cx, &w.expr, &mut tmp, Some(&arg))
                    || !walker(cx, &w.result, &mut inner, case)
                {
                    return false;
                }
            }
            if !walker(cx, &c.defresult, &mut inner, case) {
                return false;
            }
            (c.casecollid, derived(c.casecollid, &inner))
        }
        Expr::CaseTest(c) => {
            let Some(arg) = case else {
                return false;
            };
            (c.collation, derived(c.collation, arg))
        }
        Expr::Array(a) => {
            if !walk_all(cx, &a.elements, &mut inner, case) {
                return false;
            }
            (a.array_collid, derived(a.array_collid, &inner))
        }
        Expr::Aggref(a) => {
            // only in a grouping, and a non-split one (ours always are)
            if !cx.upper || a.agglevelsup != 0 || !cx.shippable(a.aggfnoid, PG_PROC) {
                return false;
            }
            let args = (a.aggdirectargs.iter()).chain(a.args.iter().map(|t| &t.expr));
            if !walk_all(cx, args, &mut inner, case) {
                return false;
            }
            // a non-default sort operator must be shippable
            for sc in &a.aggorder {
                let e = &a.args[crate::plan::sort_group_col(&a.args, sc)].expr;
                let (lt, _, gt) = default_sort_ops(cx.cat, e.typ());
                if sc.sortop != lt && sc.sortop != gt && !cx.shippable(sc.sortop, PG_OPERATOR) {
                    return false;
                }
            }
            if let Some(f) = &a.aggfilter
                && !walker(cx, f, &mut inner, case)
            {
                return false;
            }
            if !input_collation_ok(a.inputcollid, &inner) {
                return false;
            }
            (a.aggcollid, derived(a.aggcollid, &inner))
        }
        _ => return false,
    };
    if !cx.shippable(e.typ(), PG_TYPE) {
        return false;
    }
    if state > outer.state {
        *outer = Loc { collation, state };
    } else if state == outer.state && state == Collate::Safe && collation != outer.collation {
        if outer.collation == DEFAULT_COLLATION {
            outer.collation = collation;
        } else if collation != DEFAULT_COLLATION {
            outer.state = Collate::Unsafe;
        }
    }
    true
}

/// A type's default btree `<` and `>` (`lookup_type_cache`'s
/// `lt_opr`, `gt_opr`; 0 without a default opclass).
pub(crate) fn default_sort_ops(cat: &CatalogSnapshot, typ: Oid) -> (Oid, Oid, Oid) {
    crate::analyze::sort_group_ops(cat, cat.base_type(typ)).unwrap_or((0, 0, 0))
}

/// `is_foreign_param`: `e` would be sent as a parameter (another
/// relation's Var, a Param).
// matches contrib/postgres_fdw/deparse.c is_foreign_param
pub(crate) fn is_foreign_param(cx: &Ctx, e: &Expr) -> bool {
    match e {
        Expr::Var(v) => v.varlevelsup > 0 || cx.var_rel(v.varno).is_none(),
        Expr::Param(_) => true,
        Expr::SubPlan(sp) => is_initplan(sp),
        _ => false,
    }
}

/// `quote_identifier`.
pub(crate) fn quote_ident(s: &str) -> String {
    guc::quote_identifier(s, false)
}

/// `deparseStringLiteral`.
pub(crate) fn string_literal(buf: &mut String, val: &str) {
    if val.contains('\\') {
        buf.push('E');
    }
    buf.push('\'');
    for c in val.chars() {
        if c == '\'' || c == '\\' {
            buf.push(c);
        }
        buf.push(c);
    }
    buf.push('\'');
}

fn pg_catalog_path() -> SearchPath {
    SearchPath {
        path: vec![PG_CATALOG],
        creation: None,
        temp_creation_pending: false,
        temp: None,
        role: 0,
    }
}

/// `deparse_type_name`: `format_type_extended` with the type modifier,
/// qualified outside pg_catalog.
pub(crate) fn type_name(cat: &CatalogSnapshot, typ: Oid, typmod: i32) -> String {
    let sp = pg_catalog_path();
    let cx = crate::analyze::Cx {
        cat,
        sp: &sp,
        sql: "",
        dt: typeio::default_dt(),
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    crate::analyze::format_type_with_typemod(&cx, typ, typmod)
}

/// The text of value `d` of type `typ`, output with the remote session's
/// settings (`set_transmission_modes`).
pub(crate) fn output(cat: &CatalogSnapshot, typ: Oid, d: &types::Datum) -> String {
    let sp = pg_catalog_path();
    let io = IoCx {
        cat,
        sp: &sp,
        cfg: types::OutputConfig {
            extra_float_digits: 3,
            ..Default::default()
        },
        dt: typeio::default_dt(),
        env: None,
    };
    typeio::output(&io, typ, d).unwrap_or_default()
}

/// The remote name of column `attnum` of `relid` (`column_name` option).
pub(crate) fn column_name(cx: &Ctx, relid: Oid, attnum: i16) -> String {
    if let Some(v) = cx
        .cat
        .columns(relid)
        .iter()
        .find(|a| a.attnum == attnum)
        .and_then(|a| a.attfdwoptions.as_ref())
        .and_then(|items| {
            items
                .iter()
                .map(|i| crate::fdw::untransform(i))
                .find(|(k, _)| k == "column_name")
        })
    {
        return v.1;
    }
    cx.cat
        .columns(relid)
        .iter()
        .find(|a| a.attnum == attnum)
        .map_or_else(String::new, |a| a.attname.clone())
}

/// `deparseRelation`.
pub(crate) fn relation(cat: &CatalogSnapshot, relid: Oid) -> String {
    let opts = cat
        .foreign_table(relid)
        .and_then(|f| f.ftoptions.clone())
        .unwrap_or_default();
    let get = |n: &str| {
        opts.iter()
            .map(|o| crate::fdw::untransform(o))
            .find(|(k, _)| k == n)
            .map(|(_, v)| v)
    };
    let rel = cat.rel(relid);
    let nsp = get("schema_name").unwrap_or_else(|| {
        rel.and_then(|r| cat.namespace(r.relnamespace))
            .map_or_else(String::new, |n| n.nspname.clone())
    });
    let name =
        get("table_name").unwrap_or_else(|| rel.map_or_else(String::new, |r| r.relname.clone()));
    format!("{}.{}", quote_ident(&nsp), quote_ident(&name))
}

/// `deparseColumnRef` of a column of the scanned table.
fn column_ref(cx: &Ctx, buf: &mut String, attnum: i16) {
    column_ref_of(cx, buf, cx.relid, cx.qualify, attnum)
}

/// `deparseColumnRef` of column `attnum` of `relid`, qualified with
/// `r<qualify>` if not 0.
fn column_ref_of(cx: &Ctx, buf: &mut String, relid: Oid, qualify: usize, attnum: i16) {
    let cx = &Ctx {
        relid,
        qualify,
        rels: &[],
        subqs: &[],
        upper: false,
        ..*cx
    };
    let q = |buf: &mut String| {
        if cx.qualify > 0 {
            buf.push_str(&format!("r{}.", cx.qualify));
        }
    };
    match attnum {
        -1 => {
            q(buf);
            buf.push_str("ctid");
        }
        a if a < 0 => {
            let v = if a == -6 { cx.relid } else { 0 };
            if cx.qualify > 0 {
                buf.push_str(&format!(
                    "CASE WHEN (r{}.*)::text IS NOT NULL THEN {v} END",
                    cx.qualify
                ));
            } else {
                buf.push_str(&v.to_string());
            }
        }
        0 => {
            let all: Vec<i16> = live_columns(cx.cat, cx.relid);
            if cx.qualify > 0 {
                buf.push_str(&format!(
                    "CASE WHEN (r{}.*)::text IS NOT NULL THEN ",
                    cx.qualify
                ));
            }
            buf.push_str("ROW(");
            target_list(cx, buf, &all, false);
            buf.push(')');
            if cx.qualify > 0 {
                buf.push_str(" END");
            }
        }
        a => {
            q(buf);
            buf.push_str(&quote_ident(&column_name(cx, cx.relid, a)));
        }
    }
}

/// The attnums of the table's columns that aren't dropped.
pub(crate) fn live_columns(cat: &CatalogSnapshot, relid: Oid) -> Vec<i16> {
    cat.columns(relid)
        .iter()
        .filter(|a| !a.attisdropped)
        .map(|a| a.attnum)
        .collect()
}

/// `deparseTargetList`: columns `attrs` (attnum order, ctid last) as
/// retrieved; returns the retrieved attnums.
pub(crate) fn target_list(cx: &Ctx, buf: &mut String, attrs: &[i16], returning: bool) -> Vec<i16> {
    let mut retrieved = Vec::new();
    let wholerow = attrs.contains(&0);
    let mut first = true;
    let mut sep = |buf: &mut String| {
        if !first {
            buf.push_str(", ");
        } else if returning {
            buf.push_str(" RETURNING ");
        }
        first = false;
    };
    for a in live_columns(cx.cat, cx.relid) {
        if wholerow || attrs.contains(&a) {
            sep(buf);
            column_ref(cx, buf, a);
            retrieved.push(a);
        }
    }
    if attrs.contains(&-1) {
        sep(buf);
        column_ref(cx, buf, -1);
        retrieved.push(-1);
    }
    if retrieved.is_empty() && !returning {
        buf.push_str("NULL");
    }
    retrieved
}

/// Expression deparsing state (`deparse_expr_cxt`): `params` collects the
/// expressions sent as `$n` (`None`: print placeholders instead).
pub(crate) struct Expr2Sql<'a, 'b> {
    pub cx: &'a Ctx<'a>,
    pub buf: String,
    pub params: Option<&'b mut Vec<Expr>>,
    /// Where each `$n` in `buf` is: (byte offset, n).
    pub marks: Vec<(usize, usize)>,
}

impl Expr2Sql<'_, '_> {
    /// `appendConditions`.
    pub(crate) fn conditions(&mut self, exprs: &[Expr]) {
        for (i, e) in exprs.iter().enumerate() {
            if i > 0 {
                self.buf.push_str(" AND ");
            }
            self.buf.push('(');
            self.expr(e);
            self.buf.push(')');
        }
    }

    fn param(&mut self, e: &Expr, typ: Oid, typmod: i32) {
        let name = type_name(self.cx.cat, typ, typmod);
        match &mut self.params {
            Some(list) => {
                let i = match list.iter().position(|p| p == e) {
                    Some(i) => i + 1,
                    None => {
                        list.push(e.clone());
                        list.len()
                    }
                };
                self.marks.push((self.buf.len(), i));
                self.buf.push_str(&format!("${i}::{name}"));
            }
            None => self
                .buf
                .push_str(&format!("((SELECT null::{name})::{name})")),
        }
    }

    /// `deparseExpr`.
    pub(crate) fn expr(&mut self, e: &Expr) {
        match e {
            Expr::Var(v) if v.varlevelsup == 0 && self.cx.var_rel(v.varno).is_some() => {
                // deparseVar: a column of a lower subquery is its alias
                if let Some(sq) = self.cx.subqs.iter().find(|q| q.relids.contains(&v.varno)) {
                    let k = sq.cols.iter().position(|c| *c == (v.varno, v.varattno));
                    self.buf
                        .push_str(&format!("s{}.c{}", sq.index, k.map_or(0, |k| k + 1)));
                    return;
                }
                let (relid, q) = self.cx.var_rel(v.varno).expect("checked");
                column_ref_of(self.cx, &mut self.buf, relid, q, v.varattno)
            }
            Expr::Var(v) => self.param(e, v.vartype, v.vartypmod),
            Expr::Const(c) => self.constant(c, 0),
            Expr::Param(p) => self.param(e, p.paramtype, p.paramtypmod),
            Expr::SubPlan(sp) => self.param(e, sp.typ, sp.typmod),
            Expr::SubscriptingRef(sr) => {
                self.buf.push('(');
                if matches!(sr.refexpr, Expr::Var(_)) {
                    self.expr(&sr.refexpr);
                } else {
                    self.buf.push('(');
                    self.expr(&sr.refexpr);
                    self.buf.push(')');
                }
                for (i, up) in sr.refupperindexpr.iter().enumerate() {
                    self.buf.push('[');
                    if let Some(Some(lo)) = sr.reflowerindexpr.get(i) {
                        self.expr(lo);
                        self.buf.push(':');
                    }
                    if let Some(up) = up {
                        self.expr(up);
                    }
                    self.buf.push(']');
                }
                self.buf.push(')');
            }
            Expr::Func(f) => self.func(f),
            Expr::Op(o) if o.kind == OpKind::Distinct => {
                self.buf.push('(');
                self.expr(&o.args[0]);
                self.buf.push_str(" IS DISTINCT FROM ");
                self.expr(&o.args[1]);
                self.buf.push(')');
            }
            Expr::Op(o) => self.op(o),
            Expr::ScalarArrayOp(o) => {
                self.buf.push('(');
                self.expr(&o.args[0]);
                self.buf.push(' ');
                self.operator_name(o.opno);
                self.buf
                    .push_str(if o.use_or { " ANY (" } else { " ALL (" });
                self.expr(&o.args[1]);
                self.buf.push_str("))");
            }
            Expr::Relabel(r) => {
                self.expr(&r.arg);
                if r.relabelformat != CoercionForm::ImplicitCast {
                    let t = type_name(self.cx.cat, r.resulttype, r.resulttypmod);
                    self.buf.push_str(&format!("::{t}"));
                }
            }
            Expr::ArrayCoerce(a) => {
                self.expr(&a.arg);
                if a.coerceformat != CoercionForm::ImplicitCast {
                    let t = type_name(self.cx.cat, a.resulttype, a.resulttypmod);
                    self.buf.push_str(&format!("::{t}"));
                }
            }
            Expr::Bool(b) => {
                if b.boolop == BoolExprType::Not {
                    self.buf.push_str("(NOT ");
                    self.expr(&b.args[0]);
                    self.buf.push(')');
                    return;
                }
                let op = if b.boolop == BoolExprType::And {
                    " AND "
                } else {
                    " OR "
                };
                self.buf.push('(');
                for (i, a) in b.args.iter().enumerate() {
                    if i > 0 {
                        self.buf.push_str(op);
                    }
                    self.expr(a);
                }
                self.buf.push(')');
            }
            Expr::NullTest(n) => {
                self.buf.push('(');
                self.expr(&n.arg);
                let t = n.arg.typ();
                let rowtype = t == 2249
                    || self
                        .cx
                        .cat
                        .typ(self.cx.cat.base_type(t))
                        .is_some_and(|t| t.typtype == b'c');
                let is_null = n.nulltesttype == NullTestType::IsNull;
                self.buf.push_str(match (n.argisrow || !rowtype, is_null) {
                    (true, true) => " IS NULL)",
                    (true, false) => " IS NOT NULL)",
                    (false, true) => " IS NOT DISTINCT FROM NULL)",
                    (false, false) => " IS DISTINCT FROM NULL)",
                });
            }
            Expr::Case(c) => {
                self.buf.push_str("(CASE");
                if let Some(a) = &c.arg {
                    self.buf.push(' ');
                    self.expr(a);
                }
                for w in &c.args {
                    self.buf.push_str(" WHEN ");
                    match (&c.arg, &w.expr) {
                        (Some(_), Expr::Op(o)) => self.expr(&o.args[1]),
                        _ => self.expr(&w.expr),
                    }
                    self.buf.push_str(" THEN ");
                    self.expr(&w.result);
                }
                self.buf.push_str(" ELSE ");
                self.expr(&c.defresult);
                self.buf.push_str(" END)");
            }
            Expr::Array(a) => {
                self.buf.push_str("ARRAY[");
                for (i, el) in a.elements.iter().enumerate() {
                    if i > 0 {
                        self.buf.push_str(", ");
                    }
                    self.expr(el);
                }
                self.buf.push(']');
                if a.elements.is_empty() {
                    let t = type_name(self.cx.cat, a.array_typeid, -1);
                    self.buf.push_str(&format!("::{t}"));
                }
            }
            Expr::Aggref(a) => self.aggref(a),
            _ => self.buf.push_str("NULL"),
        }
    }

    /// `deparseAggref`.
    // matches contrib/postgres_fdw/deparse.c deparseAggref
    fn aggref(&mut self, a: &Aggref) {
        self.function_name(a.aggfnoid);
        self.buf.push('(');
        if !a.aggdistinct.is_empty() {
            self.buf.push_str("DISTINCT ");
        }
        if a.aggkind != b'n' {
            for (i, d) in a.aggdirectargs.iter().enumerate() {
                if i > 0 {
                    self.buf.push_str(", ");
                }
                self.expr(d);
            }
            self.buf.push_str(") WITHIN GROUP (ORDER BY ");
            self.agg_order_by(&a.aggorder, &a.args);
        } else {
            if a.aggstar {
                self.buf.push('*');
            } else {
                let nargs = a.args.iter().filter(|t| !t.resjunk).count();
                for (i, t) in a.args.iter().filter(|t| !t.resjunk).enumerate() {
                    if i > 0 {
                        self.buf.push_str(", ");
                    }
                    if a.aggvariadic && i + 1 == nargs {
                        self.buf.push_str("VARIADIC ");
                    }
                    self.expr(&t.expr);
                }
            }
            if !a.aggorder.is_empty() {
                self.buf.push_str(" ORDER BY ");
                self.agg_order_by(&a.aggorder, &a.args);
            }
        }
        if let Some(f) = &a.aggfilter {
            self.buf.push_str(") FILTER (WHERE ");
            self.expr(f);
        }
        self.buf.push(')');
    }

    /// `appendAggOrderBy`.
    fn agg_order_by(&mut self, order: &[SortGroupClause], args: &[TargetEntry]) {
        for (i, sc) in order.iter().enumerate() {
            if i > 0 {
                self.buf.push_str(", ");
            }
            let e = &args[crate::plan::sort_group_col(args, sc)].expr;
            // deparseSortGroupClause
            match e {
                Expr::Const(c) => self.constant(c, 1),
                Expr::Var(_) => self.expr(e),
                _ => {
                    self.buf.push('(');
                    self.expr(e);
                    self.buf.push(')');
                }
            }
            self.order_suffix(sc.sortop, e.typ(), sc.nulls_first);
        }
    }

    /// `appendOrderBySuffix`.
    pub(crate) fn order_suffix(&mut self, sortop: Oid, typ: Oid, nulls_first: bool) {
        let (lt, _, gt) = default_sort_ops(self.cx.cat, typ);
        if sortop == lt {
            self.buf.push_str(" ASC");
        } else if sortop == gt {
            self.buf.push_str(" DESC");
        } else {
            self.buf.push_str(" USING ");
            self.operator_name(sortop);
        }
        self.buf.push_str(if nulls_first {
            " NULLS FIRST"
        } else {
            " NULLS LAST"
        });
    }

    /// `deparseConst`: `showtype` -1 never labels, -2 labels only
    /// non-strings, 0 as needed, 1 always.
    // matches contrib/postgres_fdw/deparse.c deparseConst
    fn constant(&mut self, c: &Const, showtype: i32) {
        let cat = self.cx.cat;
        let Some(d) = &c.value else {
            self.buf.push_str("NULL");
            if showtype >= 0 {
                let t = type_name(cat, c.consttype, c.consttypmod);
                self.buf.push_str(&format!("::{t}"));
            }
            return;
        };
        let ext = output(cat, c.consttype, d);
        let (mut isfloat, mut isstring) = (false, false);
        match c.consttype {
            typoid::INT2
            | typoid::INT4
            | typoid::INT8
            | typoid::OID
            | typoid::FLOAT4
            | typoid::FLOAT8
            | 1700 => {
                if ext.chars().all(|ch| "0123456789+-eE.".contains(ch)) {
                    if ext.starts_with('+') || ext.starts_with('-') {
                        self.buf.push_str(&format!("({ext})"));
                    } else {
                        self.buf.push_str(&ext);
                    }
                    isfloat = ext.contains(['e', 'E', '.']);
                } else {
                    self.buf.push_str(&format!("'{ext}'"));
                }
            }
            1560 | 1562 => self.buf.push_str(&format!("B'{ext}'")),
            typoid::BOOL => self.buf.push_str(if ext == "t" { "true" } else { "false" }),
            _ => {
                string_literal(&mut self.buf, &ext);
                isstring = true;
            }
        }
        if showtype == -1 {
            return;
        }
        let needlabel = match c.consttype {
            typoid::BOOL | typoid::INT4 | crate::exec::typeio::oid::UNKNOWN => false,
            1700 => !isfloat || c.consttypmod >= 0,
            _ if showtype == -2 => !isstring,
            _ => true,
        };
        if needlabel || showtype > 0 {
            let t = type_name(cat, c.consttype, c.consttypmod);
            self.buf.push_str(&format!("::{t}"));
        }
    }

    /// `deparseFuncExpr`.
    fn func(&mut self, f: &FuncExpr) {
        match f.funcformat {
            CoercionForm::ImplicitCast => return self.expr(&f.args[0]),
            CoercionForm::ExplicitCast => {
                // exprIsLengthCoercion
                let typmod = match f.args.get(1) {
                    Some(Expr::Const(Const {
                        consttype: typoid::INT4,
                        value: Some(v),
                        ..
                    })) => v.as_i32(),
                    _ => -1,
                };
                self.expr(&f.args[0]);
                let t = type_name(self.cx.cat, f.funcresulttype, typmod);
                self.buf.push_str(&format!("::{t}"));
                return;
            }
            _ => {}
        }
        self.function_name(f.funcid);
        self.buf.push('(');
        for (i, a) in f.args.iter().enumerate() {
            if i > 0 {
                self.buf.push_str(", ");
            }
            if f.funcvariadic && i + 1 == f.args.len() {
                self.buf.push_str("VARIADIC ");
            }
            self.expr(a);
        }
        self.buf.push(')');
    }

    /// `appendFunctionName`.
    pub(crate) fn function_name(&mut self, funcid: Oid) {
        let cat = self.cx.cat;
        let Some(p) = cat.proc(funcid) else {
            return;
        };
        if p.pronamespace != PG_CATALOG {
            let n = cat
                .namespace(p.pronamespace)
                .map_or("", |n| n.nspname.as_str());
            self.buf.push_str(&format!("{}.", quote_ident(n)));
        }
        self.buf.push_str(&quote_ident(&p.proname));
    }

    /// `deparseOperatorName`.
    pub(crate) fn operator_name(&mut self, opno: Oid) {
        let cat = self.cx.cat;
        let Some(o) = cat.oper(opno) else {
            return;
        };
        if o.oprnamespace != PG_CATALOG {
            let n = cat
                .namespace(o.oprnamespace)
                .map_or("", |n| n.nspname.as_str());
            self.buf
                .push_str(&format!("OPERATOR({}.{})", quote_ident(n), o.oprname));
        } else {
            self.buf.push_str(&o.oprname);
        }
    }

    /// `deparseOpExpr`.
    fn op(&mut self, o: &OpExpr) {
        let plain_var = |e: &Expr| {
            let e = match e {
                Expr::Relabel(r) if r.relabelformat == CoercionForm::ImplicitCast => &*r.arg,
                e => e,
            };
            matches!(e, Expr::Var(v) if v.varlevelsup == 0)
        };
        self.buf.push('(');
        let right = o.args.last().unwrap();
        let mut suppress_right = false;
        if o.args.len() == 2 {
            let left = &o.args[0];
            let mut suppress_left = false;
            if left.typ() == right.typ() {
                if matches!(left, Expr::Const(_)) {
                    suppress_left = plain_var(right);
                } else if matches!(right, Expr::Const(_)) {
                    suppress_right = plain_var(left);
                }
            }
            match left {
                Expr::Const(c) if suppress_left => self.constant(c, -2),
                _ => self.expr(left),
            }
            self.buf.push(' ');
        }
        self.operator_name(o.opno);
        self.buf.push(' ');
        match right {
            Expr::Const(c) if suppress_right => self.constant(c, -2),
            _ => self.expr(right),
        }
        self.buf.push(')');
    }
}
