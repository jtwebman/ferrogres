//! Remote SQL for postgres_fdw (contrib/postgres_fdw/deparse.c and
//! shippable.c), over the extension API's expression views: which
//! conditions can run remotely, and their text.
//!
//! The remote session runs with `search_path = pg_catalog`, so anything
//! outside pg_catalog is schema-qualified.

use ext::fdw::{BoolOp, CoercionForm, Expr, ForeignTable};
use ext::{Cx, Datum, Oid, typoid};

const DEFAULT_COLLATION: Oid = 100;
const PG_CATALOG: Oid = 11;
const PG_PROC: Oid = 1255;
pub(super) const PG_OPERATOR: Oid = 2617;
const PG_TYPE: Oid = 1247;
const NUMERIC: Oid = 1700;
const UNKNOWN: Oid = 705;
const RECORD: Oid = 2249;

/// What a deparse is for.
pub(super) struct Ctx<'a> {
    pub cx: &'a dyn Cx,
    /// The scanned table (a join's: its first).
    pub table: &'a ForeignTable,
    /// Qualify columns with `r<n>` (joins); 0: no qualifier.
    pub qualify: usize,
    /// A join's base relations (range table index, table): a Var of one
    /// is `r<n>.col`, of another relation a parameter. Empty: a scan of
    /// `table`.
    pub rels: &'a [(usize, ForeignTable)],
    /// The relations deparsed as subqueries (`lower_subquery_rels`).
    pub subqs: &'a [Subq],
    /// A grouping's: aggregates may run remotely (`IS_UPPER_REL`).
    pub upper: bool,
    /// The `extensions` server option.
    pub exts: &'a [Oid],
}

/// A relation deparsed as a subquery: its base relations, alias index
/// (`relation_index`) and the columns it returns.
#[derive(Clone, Debug)]
pub(super) struct Subq {
    pub relids: Vec<usize>,
    pub index: usize,
    pub cols: Vec<(usize, i16)>,
}

impl<'a> Ctx<'a> {
    pub(super) fn new(cx: &'a dyn Cx, table: &'a ForeignTable, exts: &'a [Oid]) -> Self {
        Ctx {
            cx,
            table,
            qualify: 0,
            rels: &[],
            subqs: &[],
            upper: false,
            exts,
        }
    }

    /// A Var's table and the qualifier of its columns (`None`: another
    /// relation's).
    fn var_rel(&self, rti: usize) -> Option<(&'a ForeignTable, usize)> {
        if self.rels.is_empty() {
            return Some((self.table, self.qualify));
        }
        (self.rels.iter())
            .find(|r| r.0 == rti)
            .map(|(rti, t)| (t, *rti))
    }

    /// `is_shippable`.
    // matches contrib/postgres_fdw/shippable.c is_shippable
    pub(super) fn shippable(&self, oid: Oid, class: Oid) -> bool {
        if oid < 10000 {
            return true;
        }
        !self.exts.is_empty()
            && (self.cx.extension_of(class, oid)).is_some_and(|e| self.exts.contains(&e))
    }
}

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
pub(super) fn is_foreign_expr(cx: &Ctx, e: &Expr) -> bool {
    let mut loc = NONE;
    if !walker(cx, e, &mut loc, None) || loc.state == Collate::Unsafe {
        return false;
    }
    !is_mutable(cx.cx, e)
}

/// `contain_mutable_functions`.
pub(super) fn is_mutable(cx: &dyn Cx, e: &Expr) -> bool {
    let vol = |f: Oid| cx.proc_info(f).is_some_and(|p| p.volatility != b'i');
    let op = |opno: Oid, funcid: Oid| match funcid {
        0 => vol(cx.operator_info(opno).map_or(0, |o| o.code)),
        f => vol(f),
    };
    let me = match e {
        Expr::Func { funcid, .. } => vol(*funcid),
        Expr::Op { opno, funcid, .. }
        | Expr::Distinct { opno, funcid, .. }
        | Expr::ScalarArrayOp { opno, funcid, .. } => op(*opno, *funcid),
        Expr::Aggref(a) => vol(a.aggfnoid),
        _ => false,
    };
    me || e.children().into_iter().any(|c| is_mutable(cx, c))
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

/// `strip_implicit_coercions`.
fn strip_implicit(e: &Expr) -> &Expr {
    match e {
        Expr::Relabel {
            arg,
            implicit: true,
            ..
        }
        | Expr::ArrayCoerce {
            arg,
            implicit: true,
            ..
        } => strip_implicit(arg),
        Expr::Func {
            format: CoercionForm::ImplicitCast,
            args,
            ..
        } if !args.is_empty() => strip_implicit(&args[0]),
        e => e,
    }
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
            if v.levelsup == 0 {
                if v.attno < 0 && v.attno != -1 || cx.var_rel(v.rti).is_none() {
                    return false;
                }
                let c = v.collation;
                (c, if c != 0 { Collate::Safe } else { Collate::None })
            } else {
                (v.collation, plain_collation(v.collation))
            }
        }
        Expr::Const {
            typid,
            collation,
            value,
            ..
        } => {
            if let Some(d) = value {
                let class = match *typid {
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
                // text search objects: any below FirstNormalObjectId
                let ts = match *typid {
                    3734 => 3602,
                    3769 => 3600,
                    _ => 0,
                };
                if ts != 0 && d.as_oid() >= 16384 && !cx.shippable(d.as_oid(), ts) {
                    return false;
                }
            }
            (*collation, plain_collation(*collation))
        }
        Expr::Param { collation, .. } | Expr::InitPlan { collation, .. } => {
            (*collation, plain_collation(*collation))
        }
        Expr::Subscript {
            collation,
            container,
            upper,
            lower,
            assign,
            ..
        } => {
            if *assign || !walk_all(cx, upper.iter().flatten(), &mut inner, case) {
                return false;
            }
            inner = NONE;
            if !walk_all(cx, lower.iter().flatten(), &mut inner, case) {
                return false;
            }
            inner = NONE;
            if !walker(cx, container, &mut inner, case) {
                return false;
            }
            (*collation, derived(*collation, &inner))
        }
        Expr::Func {
            funcid,
            collation,
            input_collation,
            args,
            ..
        } => {
            if !cx.shippable(*funcid, PG_PROC)
                || !walk_all(cx, args, &mut inner, case)
                || !input_collation_ok(*input_collation, &inner)
            {
                return false;
            }
            (*collation, derived(*collation, &inner))
        }
        Expr::Op {
            opno,
            collation,
            input_collation,
            args,
            ..
        } => {
            if !cx.shippable(*opno, PG_OPERATOR)
                || !walk_all(cx, args, &mut inner, case)
                || !input_collation_ok(*input_collation, &inner)
            {
                return false;
            }
            (*collation, derived(*collation, &inner))
        }
        Expr::Distinct {
            opno,
            input_collation,
            args,
            ..
        }
        | Expr::ScalarArrayOp {
            opno,
            input_collation,
            args,
            ..
        } => {
            if !cx.shippable(*opno, PG_OPERATOR)
                || !walk_all(cx, args, &mut inner, case)
                || !input_collation_ok(*input_collation, &inner)
            {
                return false;
            }
            (0, Collate::None)
        }
        Expr::Relabel { arg, collation, .. } => {
            if !walker(cx, arg, &mut inner, case) {
                return false;
            }
            (*collation, derived(*collation, &inner))
        }
        Expr::ArrayCoerce {
            arg,
            elem,
            collation,
            ..
        } => {
            if !matches!(**elem, Expr::Relabel { .. } | Expr::CaseTest { .. })
                || !walker(cx, arg, &mut inner, case)
            {
                return false;
            }
            (*collation, derived(*collation, &inner))
        }
        Expr::Bool { args, .. } => {
            if !walk_all(cx, args, &mut inner, case) {
                return false;
            }
            (0, Collate::None)
        }
        Expr::NullTest { arg, .. } => {
            if !walker(cx, arg, &mut inner, case) {
                return false;
            }
            (0, Collate::None)
        }
        Expr::Case {
            collation,
            arg,
            whens,
            default,
            ..
        } => {
            let mut argloc = NONE;
            if let Some(a) = arg
                && !walker(cx, a, &mut argloc, case)
            {
                return false;
            }
            for (w, r) in whens {
                if arg.is_some() {
                    let Expr::Op { args, .. } = w else {
                        return false;
                    };
                    if args.len() != 2 || !matches!(strip_implicit(&args[0]), Expr::CaseTest { .. })
                    {
                        return false;
                    }
                }
                let mut tmp = NONE;
                if !walker(cx, w, &mut tmp, Some(&argloc)) || !walker(cx, r, &mut inner, case) {
                    return false;
                }
            }
            if !walker(cx, default, &mut inner, case) {
                return false;
            }
            (*collation, derived(*collation, &inner))
        }
        Expr::CaseTest { collation, .. } => {
            let Some(arg) = case else {
                return false;
            };
            (*collation, derived(*collation, arg))
        }
        Expr::Array {
            collation,
            elements,
            ..
        } => {
            if !walk_all(cx, elements, &mut inner, case) {
                return false;
            }
            (*collation, derived(*collation, &inner))
        }
        Expr::Aggref(a) => {
            // only in a grouping, and a non-split one (ours always are)
            if !cx.upper || a.levelsup != 0 || !cx.shippable(a.aggfnoid, PG_PROC) {
                return false;
            }
            let args = (a.direct_args.iter()).chain(a.args.iter().map(|t| &t.0));
            if !walk_all(cx, args, &mut inner, case) {
                return false;
            }
            // a non-default sort operator must be shippable
            for s in &a.order {
                let Some((e, _)) = a.args.get(s.arg) else {
                    return false;
                };
                let (lt, gt) = cx.cx.type_sort_ops(e.typ());
                if s.sortop != lt && s.sortop != gt && !cx.shippable(s.sortop, PG_OPERATOR) {
                    return false;
                }
            }
            if let Some(f) = &a.filter
                && !walker(cx, f, &mut inner, case)
            {
                return false;
            }
            if !input_collation_ok(a.input_collation, &inner) {
                return false;
            }
            (a.collation, derived(a.collation, &inner))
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

/// `is_foreign_param`: `e` would be sent as a parameter (another
/// relation's Var, a Param).
// matches contrib/postgres_fdw/deparse.c is_foreign_param
pub(super) fn is_foreign_param(cx: &Ctx, e: &Expr) -> bool {
    match e {
        Expr::Var(v) => v.levelsup > 0 || cx.var_rel(v.rti).is_none(),
        Expr::Param { .. } | Expr::InitPlan { .. } => true,
        _ => false,
    }
}

/// `quote_identifier`.
pub(super) fn quote_ident(s: &str) -> String {
    ext::hooks::quote_identifier(s)
}

/// `deparseStringLiteral`.
pub(super) fn string_literal(buf: &mut String, val: &str) {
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

/// [`string_literal`] as a string.
pub(super) fn literal(val: &str) -> String {
    let mut s = String::new();
    string_literal(&mut s, val);
    s
}

/// `deparse_type_name`: `format_type_extended` with the type modifier,
/// qualified outside pg_catalog.
pub(super) fn type_name(cx: &dyn Cx, typ: Oid, typmod: i32) -> String {
    cx.format_type_extended(typ, typmod, false)
}

/// The text of value `d` of type `typ`, output with the remote session's
/// settings (`set_transmission_modes`).
pub(super) fn output(cx: &dyn Cx, typ: Oid, d: &Datum) -> String {
    cx.type_output_portable(typ, d).unwrap_or_default()
}

/// The remote name of column `attnum` of `t` (`column_name` option).
pub(super) fn column_name(t: &ForeignTable, attnum: i16) -> String {
    let Some(a) = t.columns.iter().find(|a| a.attnum == attnum) else {
        return String::new();
    };
    ext::fdw::option(&a.options, "column_name").map_or_else(|| a.name.clone(), str::to_string)
}

/// `deparseRelation`.
pub(super) fn relation(t: &ForeignTable) -> String {
    let nsp = ext::fdw::option(&t.options, "schema_name").unwrap_or(&t.schema);
    let name = ext::fdw::option(&t.options, "table_name").unwrap_or(&t.name);
    format!("{}.{}", quote_ident(nsp), quote_ident(name))
}

/// The attnums of the table's columns that aren't dropped.
pub(super) fn live_columns(t: &ForeignTable) -> Vec<i16> {
    (t.columns.iter())
        .filter(|a| !a.dropped)
        .map(|a| a.attnum)
        .collect()
}

/// `deparseColumnRef` of column `attnum` of `table`, qualified with
/// `r<qualify>` if not 0.
fn column_ref_of(cx: &Ctx, buf: &mut String, table: &ForeignTable, qualify: usize, attnum: i16) {
    let q = |buf: &mut String| {
        if qualify > 0 {
            buf.push_str(&format!("r{qualify}."));
        }
    };
    match attnum {
        -1 => {
            q(buf);
            buf.push_str("ctid");
        }
        a if a < 0 => {
            let v = if a == -6 { table.relid } else { 0 };
            if qualify > 0 {
                buf.push_str(&format!(
                    "CASE WHEN (r{qualify}.*)::text IS NOT NULL THEN {v} END"
                ));
            } else {
                buf.push_str(&v.to_string());
            }
        }
        0 => {
            let one = Ctx {
                table,
                qualify,
                rels: &[],
                subqs: &[],
                upper: false,
                ..*cx
            };
            if qualify > 0 {
                buf.push_str(&format!("CASE WHEN (r{qualify}.*)::text IS NOT NULL THEN "));
            }
            buf.push_str("ROW(");
            target_list(&one, buf, &live_columns(table), false);
            buf.push(')');
            if qualify > 0 {
                buf.push_str(" END");
            }
        }
        a => {
            q(buf);
            buf.push_str(&quote_ident(&column_name(table, a)));
        }
    }
}

/// `deparseTargetList`: columns `attrs` (attnum order, ctid last) as
/// retrieved; returns the retrieved attnums.
pub(super) fn target_list(cx: &Ctx, buf: &mut String, attrs: &[i16], returning: bool) -> Vec<i16> {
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
    for a in live_columns(cx.table) {
        if wholerow || attrs.contains(&a) {
            sep(buf);
            column_ref_of(cx, buf, cx.table, cx.qualify, a);
            retrieved.push(a);
        }
    }
    if attrs.contains(&-1) {
        sep(buf);
        column_ref_of(cx, buf, cx.table, cx.qualify, -1);
        retrieved.push(-1);
    }
    if retrieved.is_empty() && !returning {
        buf.push_str("NULL");
    }
    retrieved
}

/// Expression deparsing state (`deparse_expr_cxt`): `params` collects the
/// expressions sent as `$n` (`None`: print placeholders instead).
pub(super) struct Expr2Sql<'a, 'b> {
    pub cx: &'a Ctx<'a>,
    pub buf: String,
    pub params: Option<&'b mut Vec<Expr>>,
    /// Where each `$n` in `buf` is: (byte offset, n).
    pub marks: Vec<(usize, usize)>,
}

impl<'a, 'b> Expr2Sql<'a, 'b> {
    pub(super) fn new(cx: &'a Ctx<'a>, buf: String, params: Option<&'b mut Vec<Expr>>) -> Self {
        Expr2Sql {
            cx,
            buf,
            params,
            marks: Vec::new(),
        }
    }

    /// `appendConditions`.
    pub(super) fn conditions(&mut self, exprs: &[Expr]) {
        for (i, e) in exprs.iter().enumerate() {
            if i > 0 {
                self.buf.push_str(" AND ");
            }
            self.buf.push('(');
            self.expr(e);
            self.buf.push(')');
        }
    }

    fn type_name(&self, typ: Oid, typmod: i32) -> String {
        type_name(self.cx.cx, typ, typmod)
    }

    fn param(&mut self, e: &Expr, typ: Oid, typmod: i32) {
        let name = self.type_name(typ, typmod);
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

    fn cast(&mut self, typ: Oid, typmod: i32) {
        let t = self.type_name(typ, typmod);
        self.buf.push_str("::");
        self.buf.push_str(&t);
    }

    /// `deparseExpr`.
    pub(super) fn expr(&mut self, e: &Expr) {
        match e {
            Expr::Var(v) if v.levelsup == 0 && self.cx.var_rel(v.rti).is_some() => {
                // deparseVar: a column of a lower subquery is its alias
                if let Some(sq) = self.cx.subqs.iter().find(|q| q.relids.contains(&v.rti)) {
                    let k = sq.cols.iter().position(|c| *c == (v.rti, v.attno));
                    self.buf
                        .push_str(&format!("s{}.c{}", sq.index, k.map_or(0, |k| k + 1)));
                    return;
                }
                let (table, q) = self.cx.var_rel(v.rti).expect("checked");
                column_ref_of(self.cx, &mut self.buf, table, q, v.attno)
            }
            Expr::Var(v) => self.param(e, v.typid, v.typmod),
            Expr::Const {
                typid,
                typmod,
                value,
                ..
            } => self.constant(*typid, *typmod, value.as_ref(), 0),
            Expr::Param { typid, typmod, .. } | Expr::InitPlan { typid, typmod, .. } => {
                self.param(e, *typid, *typmod)
            }
            Expr::Subscript {
                container,
                upper,
                lower,
                ..
            } => {
                self.buf.push('(');
                if matches!(**container, Expr::Var(_)) {
                    self.expr(container);
                } else {
                    self.buf.push('(');
                    self.expr(container);
                    self.buf.push(')');
                }
                for (i, up) in upper.iter().enumerate() {
                    self.buf.push('[');
                    if let Some(Some(lo)) = lower.get(i) {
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
            Expr::Func {
                funcid,
                result,
                variadic,
                format,
                args,
                ..
            } => self.func(*funcid, *result, *variadic, *format, args),
            Expr::Distinct { args, .. } => {
                self.buf.push('(');
                self.expr(&args[0]);
                self.buf.push_str(" IS DISTINCT FROM ");
                self.expr(&args[1]);
                self.buf.push(')');
            }
            Expr::Op { opno, args, .. } => self.op(*opno, args),
            Expr::ScalarArrayOp {
                opno, use_or, args, ..
            } => {
                self.buf.push('(');
                self.expr(&args[0]);
                self.buf.push(' ');
                self.operator_name(*opno);
                self.buf.push_str(if *use_or { " ANY (" } else { " ALL (" });
                self.expr(&args[1]);
                self.buf.push_str("))");
            }
            Expr::Relabel {
                arg,
                result,
                typmod,
                implicit,
                ..
            }
            | Expr::ArrayCoerce {
                arg,
                result,
                typmod,
                implicit,
                ..
            } => {
                self.expr(arg);
                if !implicit {
                    self.cast(*result, *typmod);
                }
            }
            Expr::Bool { op, args } => {
                if *op == BoolOp::Not {
                    self.buf.push_str("(NOT ");
                    self.expr(&args[0]);
                    self.buf.push(')');
                    return;
                }
                let sep = if *op == BoolOp::And { " AND " } else { " OR " };
                self.buf.push('(');
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        self.buf.push_str(sep);
                    }
                    self.expr(a);
                }
                self.buf.push(')');
            }
            Expr::NullTest {
                arg,
                is_null,
                arg_is_row,
            } => {
                self.buf.push('(');
                self.expr(arg);
                let t = arg.typ();
                let rowtype = t == RECORD || self.cx.cx.is_rowtype(t);
                self.buf
                    .push_str(match (*arg_is_row || !rowtype, *is_null) {
                        (true, true) => " IS NULL)",
                        (true, false) => " IS NOT NULL)",
                        (false, true) => " IS NOT DISTINCT FROM NULL)",
                        (false, false) => " IS DISTINCT FROM NULL)",
                    });
            }
            Expr::Case {
                arg,
                whens,
                default,
                ..
            } => {
                self.buf.push_str("(CASE");
                if let Some(a) = arg {
                    self.buf.push(' ');
                    self.expr(a);
                }
                for (w, r) in whens {
                    self.buf.push_str(" WHEN ");
                    match (arg, w) {
                        (Some(_), Expr::Op { args, .. }) => self.expr(&args[1]),
                        _ => self.expr(w),
                    }
                    self.buf.push_str(" THEN ");
                    self.expr(r);
                }
                self.buf.push_str(" ELSE ");
                self.expr(default);
                self.buf.push_str(" END)");
            }
            Expr::Array {
                typid, elements, ..
            } => {
                self.buf.push_str("ARRAY[");
                for (i, el) in elements.iter().enumerate() {
                    if i > 0 {
                        self.buf.push_str(", ");
                    }
                    self.expr(el);
                }
                self.buf.push(']');
                if elements.is_empty() {
                    self.cast(*typid, -1);
                }
            }
            Expr::Aggref(a) => self.aggref(a),
            _ => self.buf.push_str("NULL"),
        }
    }

    /// `deparseAggref`.
    // matches contrib/postgres_fdw/deparse.c deparseAggref
    fn aggref(&mut self, a: &ext::fdw::Aggref) {
        self.function_name(a.aggfnoid);
        self.buf.push('(');
        if a.distinct {
            self.buf.push_str("DISTINCT ");
        }
        if a.kind != b'n' {
            for (i, d) in a.direct_args.iter().enumerate() {
                if i > 0 {
                    self.buf.push_str(", ");
                }
                self.expr(d);
            }
            self.buf.push_str(") WITHIN GROUP (ORDER BY ");
            self.agg_order_by(a);
        } else {
            if a.star {
                self.buf.push('*');
            } else {
                let args: Vec<&Expr> = (a.args.iter()).filter(|t| !t.1).map(|t| &t.0).collect();
                for (i, e) in args.iter().enumerate() {
                    if i > 0 {
                        self.buf.push_str(", ");
                    }
                    if a.variadic && i + 1 == args.len() {
                        self.buf.push_str("VARIADIC ");
                    }
                    self.expr(e);
                }
            }
            if !a.order.is_empty() {
                self.buf.push_str(" ORDER BY ");
                self.agg_order_by(a);
            }
        }
        if let Some(f) = &a.filter {
            self.buf.push_str(") FILTER (WHERE ");
            self.expr(f);
        }
        self.buf.push(')');
    }

    /// `appendAggOrderBy`.
    fn agg_order_by(&mut self, a: &ext::fdw::Aggref) {
        for (i, s) in a.order.iter().enumerate() {
            if i > 0 {
                self.buf.push_str(", ");
            }
            let Some((e, _)) = a.args.get(s.arg) else {
                continue;
            };
            // deparseSortGroupClause
            match e {
                Expr::Const {
                    typid,
                    typmod,
                    value,
                    ..
                } => self.constant(*typid, *typmod, value.as_ref(), 1),
                Expr::Var(_) => self.expr(e),
                _ => {
                    self.buf.push('(');
                    self.expr(e);
                    self.buf.push(')');
                }
            }
            self.order_suffix(s.sortop, e.typ(), s.nulls_first);
        }
    }

    /// `appendOrderBySuffix`.
    pub(super) fn order_suffix(&mut self, sortop: Oid, typ: Oid, nulls_first: bool) {
        let (lt, gt) = self.cx.cx.type_sort_ops(typ);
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
    fn constant(&mut self, typid: Oid, typmod: i32, value: Option<&Datum>, showtype: i32) {
        let Some(d) = value else {
            self.buf.push_str("NULL");
            if showtype >= 0 {
                self.cast(typid, typmod);
            }
            return;
        };
        let ext = output(self.cx.cx, typid, d);
        let (mut isfloat, mut isstring) = (false, false);
        match typid {
            typoid::INT2
            | typoid::INT4
            | typoid::INT8
            | typoid::OID
            | typoid::FLOAT4
            | typoid::FLOAT8
            | NUMERIC => {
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
        let needlabel = match typid {
            typoid::BOOL | typoid::INT4 | UNKNOWN => false,
            NUMERIC => !isfloat || typmod >= 0,
            _ if showtype == -2 => !isstring,
            _ => true,
        };
        if needlabel || showtype > 0 {
            self.cast(typid, typmod);
        }
    }

    /// `deparseFuncExpr`.
    fn func(
        &mut self,
        funcid: Oid,
        result: Oid,
        variadic: bool,
        format: CoercionForm,
        args: &[Expr],
    ) {
        match format {
            CoercionForm::ImplicitCast => return self.expr(&args[0]),
            CoercionForm::ExplicitCast => {
                // exprIsLengthCoercion
                let typmod = match args.get(1) {
                    Some(Expr::Const {
                        typid: typoid::INT4,
                        value: Some(v),
                        ..
                    }) => v.as_i32(),
                    _ => -1,
                };
                self.expr(&args[0]);
                self.cast(result, typmod);
                return;
            }
            _ => {}
        }
        self.function_name(funcid);
        self.buf.push('(');
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                self.buf.push_str(", ");
            }
            if variadic && i + 1 == args.len() {
                self.buf.push_str("VARIADIC ");
            }
            self.expr(a);
        }
        self.buf.push(')');
    }

    /// `appendFunctionName`.
    pub(super) fn function_name(&mut self, funcid: Oid) {
        let Some(p) = self.cx.cx.proc_info(funcid) else {
            return;
        };
        if p.namespace != PG_CATALOG {
            self.buf.push_str(&format!("{}.", quote_ident(&p.schema)));
        }
        self.buf.push_str(&quote_ident(&p.name));
    }

    /// `deparseOperatorName`.
    pub(super) fn operator_name(&mut self, opno: Oid) {
        let Some(o) = self.cx.cx.operator_info(opno) else {
            return;
        };
        if o.namespace != PG_CATALOG {
            self.buf
                .push_str(&format!("OPERATOR({}.{})", quote_ident(&o.schema), o.name));
        } else {
            self.buf.push_str(&o.name);
        }
    }

    /// `deparseOpExpr`.
    fn op(&mut self, opno: Oid, args: &[Expr]) {
        let plain_var = |e: &Expr| {
            let e = match e {
                Expr::Relabel {
                    arg,
                    implicit: true,
                    ..
                } => &**arg,
                e => e,
            };
            matches!(e, Expr::Var(v) if v.levelsup == 0)
        };
        let is_const = |e: &Expr| matches!(e, Expr::Const { .. });
        self.buf.push('(');
        let right = args.last().expect("an operator has arguments");
        let mut suppress_right = false;
        if args.len() == 2 {
            let left = &args[0];
            let mut suppress_left = false;
            if left.typ() == right.typ() {
                if is_const(left) {
                    suppress_left = plain_var(right);
                } else if is_const(right) {
                    suppress_right = plain_var(left);
                }
            }
            self.operand(left, suppress_left);
            self.buf.push(' ');
        }
        self.operator_name(opno);
        self.buf.push(' ');
        self.operand(right, suppress_right);
        self.buf.push(')');
    }

    fn operand(&mut self, e: &Expr, suppress: bool) {
        match e {
            Expr::Const {
                typid,
                typmod,
                value,
                ..
            } if suppress => self.constant(*typid, *typmod, value.as_ref(), -2),
            _ => self.expr(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals() {
        assert_eq!(literal("a'b"), "'a''b'");
        assert_eq!(literal("a\\b"), "E'a\\\\b'");
    }
}
