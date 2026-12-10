//! Query-tree deparser: src/backend/utils/adt/ruleutils.c, the parts behind
//! `pg_get_expr`, `pg_get_indexdef` and `pg_get_constraintdef` (what psql's
//! `\d` calls). Expressions over one relation's columns only; no
//! range-table namespaces, so no views/rules yet (`pg_get_viewdef` is a
//! later slice). The plan-based printer EXPLAIN uses is `explain::deparse`.
//!
//! Not here: `get_func_sql_syntax` (COERCE_SQL_SYNTAX functions print as
//! plain calls), sublinks, aggregates, window functions, foreign key and
//! exclusion constraints, index reloptions/attoptions.

use crate::exec::typeio::{self, IoCx, oid};
use crate::nodes::*;
use catalog::CatalogSnapshot;
use errors::Result;
use parser::ast::{BoolExprType, BoolTestType, CoercionForm, MinMaxOp, NullTestType};
use std::fmt::Write;
use storage::Oid;
use types::Datum;

const PG_CATALOG_NSP: Oid = 11;
const PRETTYINDENT_VAR: i32 = 4;
const PRETTYINDENT_STD: i32 = 8;
const PRETTYINDENT_LIMIT: i32 = 40;

fn quote(s: &str) -> String {
    guc::quote_identifier(s, false)
}

fn quote_qualified(nsp: Option<&str>, name: &str) -> String {
    match nsp {
        Some(n) => format!("{}.{}", quote(n), quote(name)),
        None => quote(name),
    }
}

/// `GET_PRETTY_FLAGS`: (PRETTYFLAG_PAREN, PRETTYFLAG_INDENT); the SCHEMA
/// flag is the caller's.
#[derive(Clone, Copy)]
pub(crate) struct Pretty {
    pub paren: bool,
    pub indent: bool,
    /// `PRETTYFLAG_SCHEMA`.
    pub schema: bool,
}

impl Pretty {
    pub fn flags(pretty: bool) -> Pretty {
        Pretty {
            paren: pretty,
            indent: true,
            schema: pretty,
        }
    }
}

/// Column names of one range table entry (`deparse_columns`).
#[derive(Default, Clone)]
struct Cols {
    /// By attno - 1; `None` for dropped columns.
    colnames: Vec<Option<String>>,
    /// The names to print in a column alias list.
    new_colnames: Vec<String>,
    /// Parallel to `new_colnames`: not a column of the entry as written
    /// (added since a view was made).
    is_new_col: Vec<bool>,
    printaliases: bool,
    is_join: bool,
    /// Join entries: the input entries, and which input column (0: none)
    /// each join column comes from.
    leftrti: usize,
    rightrti: usize,
    leftattnos: Vec<usize>,
    rightattnos: Vec<usize>,
    /// The names chosen for USING columns of this join.
    using_names: Vec<String>,
    /// USING names assigned by the joins above this entry.
    parent_using: Vec<String>,
}

/// A range table entry whose record columns can be followed.
#[derive(Clone)]
enum Sub {
    Query(Box<Query>),
    /// WITH query `name` of the level `levelsup` above this entry's.
    Cte(String, u32),
}

/// `deparse_namespace` without the plan fields: one query level.
#[derive(Default, Clone)]
struct Ns {
    /// `rtable_names`: `None` for joins without alias.
    names: Vec<Option<String>>,
    cols: Vec<Cols>,
    /// Names of the query's WITH items, and their queries.
    ctes: Vec<String>,
    cte_queries: Vec<Query>,
    /// What each subquery or WITH query entry reads (to resolve record
    /// fields).
    subq: Vec<Option<Sub>>,
    /// What OLD and NEW are called in the query's RETURNING.
    ret_old: Option<String>,
    ret_new: Option<String>,
    /// The row type of each relation entry (0: not a relation).
    reltypes: Vec<Oid>,
}

/// `deparse_context`: the namespaces `ns` are innermost last
/// (`deparse_context_for` makes one over a relation).
struct Dp<'a, 'b> {
    io: &'a IoCx<'b>,
    ns: Vec<Ns>,
    pretty: Pretty,
    indent_level: i32,
    buf: String,
    varprefix: bool,
    in_group_by: bool,
    var_in_order_by: bool,
    col_names_visible: bool,
    /// The view's column names (`resultDesc`).
    result_desc: Option<Vec<String>>,
    target_list: Vec<TargetEntry>,
    window_clause: Vec<WindowClause>,
    wrap_column: i32,
    /// A SQL-body function's name and input argument names, which
    /// `$n` parameters print as (`deparse_namespace.argnames`).
    funcargs: Option<(String, Vec<Option<String>>)>,
}

impl<'a, 'b> Dp<'a, 'b> {
    fn new(io: &'a IoCx<'b>, pretty: Pretty) -> Self {
        Dp {
            io,
            ns: Vec::new(),
            pretty,
            indent_level: 0,
            buf: String::new(),
            varprefix: false,
            in_group_by: false,
            var_in_order_by: false,
            col_names_visible: true,
            result_desc: None,
            target_list: Vec::new(),
            window_clause: Vec::new(),
            wrap_column: 0,
            funcargs: None,
        }
    }
}

/// `deparse_context_for`.
fn relation_ns(cat: &CatalogSnapshot, relid: Oid) -> Ns {
    let name = cat.rel(relid).map(|r| r.relname.clone());
    let colnames: Vec<Option<String>> = cat
        .columns(relid)
        .iter()
        .map(|a| (!a.attisdropped).then(|| a.attname.clone()))
        .collect();
    Ns {
        names: vec![name],
        cols: vec![Cols {
            new_colnames: colnames.iter().flatten().cloned().collect(),
            colnames,
            ..Default::default()
        }],
        ctes: Vec::new(),
        cte_queries: Vec::new(),
        subq: Vec::new(),
        ret_old: None,
        ret_new: None,
        reltypes: vec![cat.rel(relid).map_or(0, |r| r.reltype)],
    }
}

/// `generate_collation_name`.
pub(crate) fn generate_collation_name(
    cat: &CatalogSnapshot,
    sp: &catalog::SearchPath,
    c: Oid,
) -> String {
    let Some(col) = cat.collation(c) else {
        return "???".into();
    };
    let visible = col.collnamespace == PG_CATALOG_NSP || sp.path.contains(&col.collnamespace);
    let nsp = (!visible)
        .then(|| cat.namespace(col.collnamespace).map(|n| n.nspname.as_str()))
        .flatten();
    quote_qualified(nsp, &col.collname)
}

pub(crate) fn strip_implicit(e: &Expr) -> &Expr {
    match e {
        Expr::Relabel(r) if r.relabelformat == CoercionForm::ImplicitCast => strip_implicit(&r.arg),
        Expr::Func(f) if f.funcformat == CoercionForm::ImplicitCast && !f.args.is_empty() => {
            strip_implicit(&f.args[0])
        }
        Expr::CoerceViaIO(c) if c.coerceformat == CoercionForm::ImplicitCast => {
            strip_implicit(&c.arg)
        }
        Expr::CoerceToDomain(c) if c.coercionformat == CoercionForm::ImplicitCast => {
            strip_implicit(&c.arg)
        }
        Expr::ArrayCoerce(c) if c.coerceformat == CoercionForm::ImplicitCast => {
            strip_implicit(&c.arg)
        }
        _ => e,
    }
}

impl<'a, 'b> Dp<'a, 'b> {
    fn cat(&self) -> &'a CatalogSnapshot {
        self.io.cat
    }

    fn type_name(&self, t: Oid, typmod: i32) -> String {
        let cx = crate::analyze::Cx {
            cat: self.io.cat,
            sp: self.io.sp,
            dt: self.io.dt,
            sql: "",
            params: None,
            warnings: Default::default(),
            opened: Default::default(),
        };
        crate::analyze::format_type_with_typemod(&cx, t, typmod)
    }

    fn visible(&self, nsp: Oid) -> bool {
        // ponytail: namespace visibility instead of upstream's "would the
        // parser pick this very function/operator"; differs only when an
        // earlier schema hides it by an overloaded name.
        nsp == PG_CATALOG_NSP || self.io.sp.path.contains(&nsp)
    }

    fn nsp_name(&self, nsp: Oid) -> &'a str {
        self.cat()
            .namespace(nsp)
            .map_or("???", |n| n.nspname.as_str())
    }

    /// `generate_function_name`.
    fn func_name(&self, f: Oid) -> String {
        let Some(p) = self.cat().proc(f) else {
            return "???".into();
        };
        let nsp = (!self.visible(p.pronamespace)).then(|| self.nsp_name(p.pronamespace));
        quote_qualified(nsp, &p.proname)
    }

    /// `generate_operator_name`.
    fn op_name(&self, opno: Oid) -> String {
        let Some(o) = self.cat().oper(opno) else {
            return "???".into();
        };
        if self.visible(o.oprnamespace) {
            o.oprname.clone()
        } else {
            format!(
                "OPERATOR({}.{})",
                quote(self.nsp_name(o.oprnamespace)),
                o.oprname
            )
        }
    }

    /// `appendContextKeyword`.
    fn keyword(&mut self, s: &str, before: i32, after: i32, plus: i32) {
        if !self.pretty.indent {
            self.buf.push_str(s);
            return;
        }
        self.indent_level += before;
        while self.buf.ends_with(' ') {
            self.buf.pop();
        }
        self.buf.push('\n');
        let amount = if self.indent_level < PRETTYINDENT_LIMIT {
            self.indent_level.max(0) + plus
        } else {
            let a = PRETTYINDENT_LIMIT
                + (self.indent_level - PRETTYINDENT_LIMIT) / (PRETTYINDENT_STD / 2);
            a % PRETTYINDENT_LIMIT + plus
        };
        for _ in 0..amount.max(0) {
            self.buf.push(' ');
        }
        self.buf.push_str(s);
        self.indent_level = (self.indent_level + after).max(0);
    }

    fn simple_binary_op(&self, e: &Expr) -> Option<String> {
        if let Expr::Op(o) = e
            && o.args.len() == 2
        {
            let op = self.op_name(o.opno);
            if op.len() == 1 {
                return Some(op);
            }
        }
        None
    }

    /// `isSimpleNode`.
    fn is_simple(&self, node: &Expr, parent: &Expr) -> bool {
        use Expr::*;
        let cast_parent = |p: &Expr| match p {
            Func(f) => !matches!(
                f.funcformat,
                CoercionForm::ExplicitCast | CoercionForm::ImplicitCast | CoercionForm::SqlSyntax
            ),
            _ => false,
        };
        // The parents whose own punctuation delimits their arguments.
        let delimiting = |p: &Expr| {
            matches!(
                p,
                SubscriptingRef(_)
                    | Array(_)
                    | Coalesce(_)
                    | MinMax(_)
                    | Aggref(_)
                    | WindowFunc(_)
                    | Case(_)
            ) || matches!(p, Op(o) if o.kind == OpKind::NullIf)
                || matches!(p, XmlExpr(x) if x.op != parser::ast::XmlExprOp::Document)
        };
        match node {
            Var(_) | Const(_) | Param(_) | CoerceToDomainValue(_) => true,
            Row(r) if whole_row_var(r).is_some() => true,
            JsonConstructor(_) | JsonExpr(_) => true,
            XmlExpr(x) if x.op != parser::ast::XmlExprOp::Document => true,
            JsonValueExpr(j) => self.is_simple(&j.raw_expr, node),
            SubscriptingRef(_) | Array(_) | Coalesce(_) | MinMax(_) | SqlValueFunction(_)
            | NextValue(_) | Aggref(_) | WindowFunc(_) | Func(_) | Case(_) => true,
            CoerceToDomain(c) => self.is_simple(&c.arg, node),
            Relabel(c) => self.is_simple(&c.arg, node),
            CoerceViaIO(c) => self.is_simple(&c.arg, node),
            ArrayCoerce(c) => self.is_simple(&c.arg, node),
            Collate(_) => false,
            FieldSelect(_) => !matches!(parent, FieldSelect(_)),
            Op(o) if o.kind == OpKind::NullIf => true,
            Op(_) | SubLink(_) | NullTest(_) | BooleanTest(_) | JsonIsPredicate(_) | XmlExpr(_) => {
                if self.pretty.paren
                    && let Op(po) = parent
                    && po.kind == OpKind::Op
                    && matches!(node, Op(o) if o.kind == OpKind::Op)
                {
                    let Some(op) = self.simple_binary_op(node) else {
                        return false;
                    };
                    let lo = |s: &str| s.starts_with(['+', '-']);
                    let hi = |s: &str| s.starts_with(['*', '/', '%']);
                    if !(lo(&op) || hi(&op)) {
                        return false;
                    }
                    let Some(pop) = self.simple_binary_op(parent) else {
                        return false;
                    };
                    if !(lo(&pop) || hi(&pop)) {
                        return false;
                    }
                    if hi(&op) && lo(&pop) {
                        return true;
                    }
                    if lo(&op) && hi(&pop) {
                        return false;
                    }
                    // Same priority: parens only needed for a - (b - c).
                    return std::ptr::eq(node, &po.args[0]);
                }
                match parent {
                    Func(_) => cast_parent(parent),
                    Bool(_) => true,
                    p if delimiting(p) => true,
                    _ => false,
                }
            }
            Bool(b) => match parent {
                Bool(pb) => {
                    self.pretty.paren
                        && match b.boolop {
                            BoolExprType::Not | BoolExprType::And => true,
                            BoolExprType::Or => pb.boolop == BoolExprType::Or,
                        }
                }
                Func(_) => cast_parent(parent),
                p => delimiting(p),
            },
            _ => false,
        }
    }

    fn xml_expr(&mut self, x: &crate::nodes::XmlExpr, e: &Expr) {
        let mut buf = std::mem::take(&mut self.buf);
        let t = self.type_name(x.typ, x.typmod);
        deparse_xml_expr(&mut buf, x, self.pretty.paren, &t, &mut |buf, a, how| {
            std::mem::swap(buf, &mut self.buf);
            match how {
                XmlArg::Expr(show) => self.expr(a, show),
                XmlArg::Paren => self.expr_paren(a, false, e),
            }
            std::mem::swap(buf, &mut self.buf);
        });
        self.buf = buf;
    }

    /// `get_rule_expr_paren`.
    fn expr_paren(&mut self, node: &Expr, showimplicit: bool, parent: &Expr) {
        let need = self.pretty.paren && !self.is_simple(node, parent);
        if need {
            self.buf.push('(');
        }
        self.expr(node, showimplicit);
        if need {
            self.buf.push(')');
        }
    }

    fn list(&mut self, es: &[Expr]) {
        for (i, e) in es.iter().enumerate() {
            if i > 0 {
                self.buf.push_str(", ");
            }
            self.expr(e, true);
        }
    }

    /// `get_rule_expr_toplevel`: a whole-row Var prints as `t.*::type`.
    fn expr_toplevel(&mut self, e: &Expr, showimplicit: bool) {
        match e {
            Expr::Var(v) => {
                self.variable(v, true);
            }
            Expr::Row(r)
                if let Some(v) = whole_row_var(r)
                    && self.whole_row_child(&v, r.row_typeid).is_none() =>
            {
                self.variable(&v, true);
            }
            _ => self.expr(e, showimplicit),
        }
    }

    /// `get_rule_list_toplevel`.
    fn list_toplevel(&mut self, es: &[Expr], showimplicit: bool) {
        for (i, e) in es.iter().enumerate() {
            if i > 0 {
                self.buf.push_str(", ");
            }
            self.expr_toplevel(e, showimplicit);
        }
    }

    /// The child relation's type when whole-row Var `v` was converted to
    /// the parent type `row_typeid` (stock: ConvertRowtypeExpr over the Var).
    fn whole_row_child(&self, v: &Var, row_typeid: Oid) -> Option<Oid> {
        let n = self.ns.len();
        (v.varlevelsup as usize)
            .lt(&n)
            .then(|| &self.ns[n - 1 - v.varlevelsup as usize])
            .and_then(|ns| ns.reltypes.get(v.varno.wrapping_sub(1)))
            .copied()
            .filter(|&t| t != 0 && t != row_typeid)
    }

    fn open(&mut self) {
        if !self.pretty.paren {
            self.buf.push('(');
        }
    }

    fn close(&mut self) {
        if !self.pretty.paren {
            self.buf.push(')');
        }
    }

    /// `get_coercion_expr`.
    fn coercion(&mut self, arg: &Expr, t: Oid, typmod: i32, parent: &Expr) {
        match arg {
            Expr::Const(c) if c.consttype == t && c.consttypmod == -1 => self.constant(c, -1),
            _ => {
                self.open();
                self.expr_paren(arg, false, parent);
                self.close();
            }
        }
        let _ = write!(self.buf, "::{}", self.type_name(t, typmod));
    }

    /// `get_const_expr`.
    fn constant(&mut self, c: &Const, showtype: i32) {
        let Some(d) = &c.value else {
            self.buf.push_str("NULL");
            if showtype >= 0 {
                let t = self.type_name(c.consttype, c.consttypmod);
                let _ = write!(self.buf, "::{t}");
                self.const_collation(c);
            }
            return;
        };
        let ext = self.const_text(c, d);
        let mut needlabel = false;
        match c.consttype {
            types::typoid::INT4 => {
                if ext.starts_with('-') {
                    let _ = write!(self.buf, "'{ext}'");
                    needlabel = true;
                } else {
                    self.buf.push_str(&ext);
                }
            }
            oid::NUMERIC => {
                if ext.starts_with(|ch: char| ch.is_ascii_digit()) && ext.contains(['e', 'E', '.'])
                {
                    self.buf.push_str(&ext);
                } else {
                    let _ = write!(self.buf, "'{ext}'");
                    needlabel = true;
                }
            }
            types::typoid::BOOL => self.buf.push_str(if ext == "t" { "true" } else { "false" }),
            _ => {
                // simple_quote_literal
                self.buf.push('\'');
                for ch in ext.chars() {
                    if ch == '\'' {
                        self.buf.push(ch);
                    }
                    self.buf.push(ch);
                }
                self.buf.push('\'');
            }
        }
        if showtype < 0 {
            return;
        }
        match c.consttype {
            types::typoid::BOOL | oid::UNKNOWN => needlabel = false,
            types::typoid::INT4 => {}
            oid::NUMERIC => needlabel |= c.consttypmod >= 0,
            _ => needlabel = true,
        }
        if needlabel || showtype > 0 {
            let t = self.type_name(c.consttype, c.consttypmod);
            let _ = write!(self.buf, "::{t}");
        }
        self.const_collation(c);
    }

    fn const_text(&self, c: &Const, d: &Datum) -> String {
        if c.consttype == oid::UNKNOWN {
            String::from_utf8_lossy(d.as_bytes())
                .trim_end_matches('\0')
                .to_string()
        } else {
            typeio::output(self.io, c.consttype, d).unwrap_or_default()
        }
    }

    fn const_collation(&mut self, c: &Const) {
        if c.constcollid != 0
            && c.constcollid != self.cat().typ(c.consttype).map_or(0, |t| t.typcollation)
        {
            let n = generate_collation_name(self.cat(), self.io.sp, c.constcollid);
            let _ = write!(self.buf, " COLLATE {n}");
        }
    }

    /// `get_func_expr`.
    fn func(&mut self, e: &Expr, f: &FuncExpr, showimplicit: bool) {
        use CoercionForm::*;
        if f.funcformat == ImplicitCast && !showimplicit {
            self.expr_paren(&f.args[0], false, e);
            return;
        }
        if matches!(f.funcformat, ExplicitCast | ImplicitCast) {
            // exprIsLengthCoercion: a typmod argument after the value.
            let typmod = match f.args.get(1) {
                Some(Expr::Const(Const {
                    consttype: types::typoid::INT4,
                    value: Some(d),
                    ..
                })) => d.as_i32(),
                _ => -1,
            };
            self.coercion(&f.args[0], f.funcresulttype, typmod, e);
            return;
        }
        if f.funcformat == SqlSyntax && self.func_sql_syntax(e, f) {
            return;
        }
        let _ = write!(self.buf, "{}(", self.func_name(f.funcid));
        let n = f.args.len();
        for (i, a) in f.args.iter().enumerate() {
            if i > 0 {
                self.buf.push_str(", ");
            }
            if f.funcvariadic && i + 1 == n {
                self.buf.push_str("VARIADIC ");
            }
            self.expr(a, true);
        }
        self.buf.push(')');
    }

    /// The JsonExpr arm of `get_rule_expr`.
    fn json_expr(&mut self, j: &JsonExpr, showimplicit: bool) {
        use crate::jsondeparse as jd;
        use parser::ast::{JsonBehaviorType as B, JsonExprOp as Op};
        self.buf.push_str(jd::op_name(j.op));
        self.expr(&j.formatted_expr, showimplicit);
        self.buf.push_str(", ");
        match &j.path_spec {
            Expr::Const(c) => self.constant(c, -1),
            e => self.expr(e, showimplicit),
        }
        if !j.passing_values.is_empty() {
            self.buf.push_str(" PASSING ");
            for (i, (n, v)) in j.passing_names.iter().zip(&j.passing_values).enumerate() {
                if i > 0 {
                    self.buf.push_str(", ");
                }
                self.expr(v, showimplicit);
                let _ = write!(self.buf, " AS {}", quote(n));
            }
        }
        if j.op != Op::Exists || j.returning.typid != types::typoid::BOOL {
            let tn = self.type_name(j.returning.typid, j.returning.typmod);
            self.buf
                .push_str(&jd::returning(&j.returning, &tn, j.op == Op::Query));
        }
        self.buf.push_str(&jd::expr_options(j));
        let default = if j.op != Op::Exists {
            B::Null
        } else {
            B::False
        };
        for (b, on) in [(&j.on_empty, "EMPTY"), (&j.on_error, "ERROR")] {
            if let Some(b) = b
                && b.btype != default
            {
                self.buf.push_str(jd::behavior_name(b.btype));
                if b.btype == B::Default
                    && let Some(e) = &b.expr
                {
                    self.expr(e, false);
                }
                let _ = write!(self.buf, " ON {on}");
            }
        }
        self.buf.push(')');
    }

    /// `get_json_behavior`.
    fn json_behavior(&mut self, b: &crate::nodes::JsonBehavior, on: &str) {
        self.buf
            .push_str(crate::jsondeparse::behavior_name(b.btype));
        if b.btype == parser::ast::JsonBehaviorType::Default
            && let Some(e) = &b.expr
        {
            self.expr(e, false);
        }
        let _ = write!(self.buf, " ON {on}");
    }

    /// `get_json_expr_options`.
    fn json_expr_options(&mut self, j: &JsonExpr, default: parser::ast::JsonBehaviorType) {
        let o = crate::jsondeparse::expr_options(j);
        self.buf.push_str(&o);
        if let Some(b) = &j.on_empty
            && b.btype != default
        {
            self.json_behavior(b, "EMPTY");
        }
        if let Some(b) = &j.on_error
            && b.btype != default
        {
            self.json_behavior(b, "ERROR");
        }
    }

    /// `get_json_table`.
    pub(crate) fn json_table(&mut self, tf: &TableFunc) {
        use parser::ast::JsonBehaviorType as B;
        if let TableFuncPlan::Xml(x) = &tf.plan {
            return self.xmltable(tf, x);
        }
        let Expr::JsonExpr(j) = &tf.docexpr else {
            return;
        };
        let TableFuncPlan::Json(JsonTablePlan::PathScan(root)) = &tf.plan else {
            return;
        };
        self.buf.push_str("JSON_TABLE(");
        if self.pretty.indent {
            self.indent_level += PRETTYINDENT_VAR;
        }
        self.keyword("", 0, 0, 0);
        self.expr(&j.formatted_expr, true);
        self.buf.push_str(", ");
        self.constant(&root.path, -1);
        let _ = write!(self.buf, " AS {}", quote(&root.name));
        if !j.passing_values.is_empty() {
            self.buf.push(' ');
            self.keyword("PASSING ", 0, 0, 0);
            if self.pretty.indent {
                self.indent_level += PRETTYINDENT_VAR;
            }
            for (i, (n, v)) in j.passing_names.iter().zip(&j.passing_values).enumerate() {
                if i > 0 {
                    self.buf.push_str(", ");
                }
                self.keyword("", 0, 0, 0);
                self.expr(v, false);
                let _ = write!(self.buf, " AS {}", quote(n));
            }
            if self.pretty.indent {
                self.indent_level -= PRETTYINDENT_VAR;
            }
        }
        self.json_table_columns(tf, root);
        if let Some(b) = &j.on_error
            && b.btype != B::EmptyArray
        {
            self.json_behavior(b, "ERROR");
        }
        if self.pretty.indent {
            self.indent_level -= PRETTYINDENT_VAR;
        }
        self.keyword(")", 0, 0, 0);
    }

    /// `get_xmltable` (showimplicit on, as get_from_clause_item calls it).
    fn xmltable(&mut self, tf: &TableFunc, x: &XmlTable) {
        self.buf.push_str("XMLTABLE(");
        if !x.ns_uris.is_empty() {
            self.buf.push_str("XMLNAMESPACES (");
            for (i, (e, n)) in x.ns_uris.iter().zip(&x.ns_names).enumerate() {
                if i > 0 {
                    self.buf.push_str(", ");
                }
                match n {
                    Some(n) => {
                        self.expr(e, true);
                        let _ = write!(self.buf, " AS {}", quote(n));
                    }
                    None => {
                        self.buf.push_str("DEFAULT ");
                        self.expr(e, true);
                    }
                }
            }
            self.buf.push_str("), ");
        }
        self.buf.push('(');
        self.expr(&x.rowexpr, true);
        self.buf.push_str(") PASSING (");
        self.expr(&tf.docexpr, true);
        self.buf.push(')');
        if !x.colexprs.is_empty() {
            self.buf.push_str(" COLUMNS ");
            for i in 0..tf.colnames.len() {
                if i > 0 {
                    self.buf.push_str(", ");
                }
                let name = quote(&tf.colnames[i]);
                if i as i32 == x.ordinalitycol {
                    let _ = write!(self.buf, "{name} FOR ORDINALITY");
                    continue;
                }
                let tn = self.type_name(tf.coltypes[i], tf.coltypmods[i]);
                let _ = write!(self.buf, "{name} {tn}");
                if let Some(d) = &x.coldefexprs[i] {
                    self.buf.push_str(" DEFAULT (");
                    self.expr(d, true);
                    self.buf.push(')');
                }
                if let Some(p) = &x.colexprs[i] {
                    self.buf.push_str(" PATH (");
                    self.expr(p, true);
                    self.buf.push(')');
                }
                if x.notnulls[i] {
                    self.buf.push_str(" NOT NULL");
                }
            }
        }
        self.buf.push(')');
    }

    /// `get_json_table_columns`.
    fn json_table_columns(&mut self, tf: &TableFunc, scan: &JsonTablePathScan) {
        use parser::ast::{JsonBehaviorType as B, JsonExprOp as Op, JsonFormatType as Ft};
        self.buf.push(' ');
        self.keyword("COLUMNS (", 0, 0, 0);
        if self.pretty.indent {
            self.indent_level += PRETTYINDENT_VAR;
        }
        for colnum in 0..tf.colnames.len() as i32 {
            if scan.col_min < 0 || colnum < scan.col_min {
                continue;
            }
            if colnum > scan.col_max {
                break;
            }
            if colnum > scan.col_min {
                self.buf.push_str(", ");
            }
            let i = colnum as usize;
            let colexpr = tf.colvalexprs[i].as_ref();
            self.keyword("", 0, 0, 0);
            let name = quote(&tf.colnames[i]);
            let Some(Expr::JsonExpr(c)) = colexpr else {
                let _ = write!(self.buf, "{name} FOR ORDINALITY");
                continue;
            };
            let tn = self.type_name(tf.coltypes[i], tf.coltypmods[i]);
            let _ = write!(self.buf, "{name} {tn}");
            let default = if c.op == Op::Exists {
                self.buf.push_str(" EXISTS");
                B::False
            } else {
                if c.op == Op::Query
                    && self
                        .cat()
                        .typ(tf.coltypes[i])
                        .is_some_and(|t| t.typcategory == b'S')
                {
                    self.buf.push_str(if c.format.format_type == Ft::Jsonb {
                        " FORMAT JSONB"
                    } else {
                        " FORMAT JSON"
                    });
                }
                B::Null
            };
            self.buf.push_str(" PATH ");
            match &c.path_spec {
                Expr::Const(k) => self.constant(k, -1),
                e => self.expr(e, true),
            }
            self.json_expr_options(c, default);
        }
        if let Some(child) = &scan.child {
            self.json_table_nested(tf, child, scan.col_min >= 0);
        }
        if self.pretty.indent {
            self.indent_level -= PRETTYINDENT_VAR;
        }
        self.keyword(")", 0, 0, 0);
    }

    /// `get_json_table_nested_columns`.
    fn json_table_nested(&mut self, tf: &TableFunc, plan: &JsonTablePlan, needcomma: bool) {
        match plan {
            JsonTablePlan::PathScan(scan) => {
                if needcomma {
                    self.buf.push(',');
                }
                self.buf.push(' ');
                self.keyword("NESTED PATH ", 0, 0, 0);
                self.constant(&scan.path, -1);
                let _ = write!(self.buf, " AS {}", quote(&scan.name));
                self.json_table_columns(tf, scan);
            }
            JsonTablePlan::SiblingJoin(l, r) => {
                self.json_table_nested(tf, l, needcomma);
                self.json_table_nested(tf, r, true);
            }
        }
    }

    /// `get_json_constructor`.
    fn json_constructor(&mut self, c: &JsonConstructorExpr) {
        use crate::jsondeparse as jd;
        let tn = self.type_name(c.returning.typid, c.returning.typmod);
        let opts = jd::ctor_options(c, &tn);
        if matches!(c.ctype, JsonCtorType::ObjectAgg | JsonCtorType::ArrayAgg) {
            let name = jd::ctor_name(c.ctype);
            let obj = c.ctype == JsonCtorType::ObjectAgg;
            match c.func.as_ref() {
                Some(Expr::Aggref(a)) => self.aggref_opts(a, Some(name), &opts, obj),
                Some(Expr::WindowFunc(w)) => self.window_func_opts(w, Some(name), &opts, obj),
                _ => self.buf.push_str("(json aggregate)"),
            }
            return;
        }
        let _ = write!(self.buf, "{}(", jd::ctor_name(c.ctype));
        if c.ctype == JsonCtorType::ArrayQuery {
            if let Some(q) = &c.orig_query {
                self.query_def(q, None, false, self.indent_level);
                if let Some(f) = &c.format {
                    self.buf.push_str(&jd::format(f));
                }
            } else if let Some(f) = &c.func {
                self.expr(f, true);
            }
        }
        for (i, a) in c.args.iter().enumerate() {
            if i > 0 {
                self.buf
                    .push_str(if c.ctype == JsonCtorType::Object && i % 2 == 1 {
                        " : "
                    } else {
                        ", "
                    });
            }
            self.expr(a, true);
        }
        self.buf.push_str(&opts);
        self.buf.push(')');
    }

    /// `printSubscripts`.
    fn subscripts(&mut self, s: &SubscriptingRef) {
        for (i, u) in s.refupperindexpr.iter().enumerate() {
            self.buf.push('[');
            if let Some(Some(l)) = s.reflowerindexpr.get(i) {
                self.expr(l, false);
            }
            if !s.reflowerindexpr.is_empty() {
                self.buf.push(':');
            }
            if let Some(u) = u {
                self.expr(u, false);
            }
            self.buf.push(']');
        }
    }

    /// `processIndirection`: print an INSERT/UPDATE target's `.field` and
    /// `[i]` assignments; returns the assigned value.
    pub(crate) fn process_indirection<'e>(&mut self, mut e: &'e Expr) -> &'e Expr {
        let mut dom = None;
        loop {
            match e {
                Expr::FieldStore(f) => {
                    let relid = self.io.cat.typ(f.resulttype).map_or(0, |t| t.typrelid);
                    let name = (self.io.cat.attribute(relid, f.fieldnums[0]))
                        .map_or(String::new(), |a| a.attname.clone());
                    let _ = write!(self.buf, ".{}", quote(&name));
                    e = &f.newvals[0];
                }
                Expr::SubscriptingRef(s) if s.refassgnexpr.is_some() => {
                    self.subscripts(s);
                    e = s.refassgnexpr.as_ref().unwrap();
                }
                Expr::CoerceToDomain(d) if d.coercionformat == CoercionForm::ImplicitCast => {
                    dom = Some(e);
                    e = &d.arg;
                }
                _ => break,
            }
        }
        // a domain coercion over a plain value: back up to it
        match dom {
            Some(d @ Expr::CoerceToDomain(c)) if std::ptr::eq(&*c.arg, e) => d,
            _ => e,
        }
    }

    /// `get_rule_expr`.
    fn expr(&mut self, e: &Expr, showimplicit: bool) {
        errors::check_stack_depth_unwind();
        match e {
            Expr::Var(v) => {
                self.variable(v, false);
            }
            Expr::Const(c) => self.constant(c, 0),
            Expr::Func(f) if f.syn.0 > 0 && self.join_column(f.syn).is_some() => {}
            Expr::Func(f) => self.func(e, f, showimplicit),
            Expr::NamedArg(n) => {
                let _ = write!(self.buf, "{} => ", quote(&n.name));
                self.expr(&n.arg, showimplicit);
            }
            Expr::Op(o) => match o.kind {
                OpKind::Op => {
                    self.open();
                    if o.args.len() == 2 {
                        self.expr_paren(&o.args[0], true, e);
                        let _ = write!(self.buf, " {} ", self.op_name(o.opno));
                        self.expr_paren(&o.args[1], true, e);
                    } else {
                        let _ = write!(self.buf, "{} ", self.op_name(o.opno));
                        self.expr_paren(&o.args[0], true, e);
                    }
                    self.close();
                }
                OpKind::Distinct => {
                    self.open();
                    self.expr_paren(&o.args[0], true, e);
                    self.buf.push_str(" IS DISTINCT FROM ");
                    self.expr_paren(&o.args[1], true, e);
                    self.close();
                }
                OpKind::NullIf => {
                    self.buf.push_str("NULLIF(");
                    self.list(&o.args);
                    self.buf.push(')');
                }
            },
            Expr::ScalarArrayOp(o) => {
                self.open();
                self.expr_paren(&o.args[0], true, e);
                let _ = write!(
                    self.buf,
                    " {} {} (",
                    self.op_name(o.opno),
                    if o.use_or { "ANY" } else { "ALL" }
                );
                self.expr_paren(&o.args[1], true, e);
                // a bare sub-SELECT would read back as an ANY/ALL sublink
                if let Expr::SubLink(sl) = &o.args[1]
                    && sl.sub_link_type == SubLinkType::Expr
                {
                    let t = self.type_name(o.args[1].typ(), o.args[1].typmod());
                    let _ = write!(self.buf, "::{t}");
                }
                self.buf.push(')');
                self.close();
            }
            Expr::Bool(b) => {
                self.open();
                match b.boolop {
                    BoolExprType::Not => {
                        self.buf.push_str("NOT ");
                        self.expr_paren(&b.args[0], false, e);
                    }
                    op => {
                        let sep = if op == BoolExprType::And {
                            " AND "
                        } else {
                            " OR "
                        };
                        for (i, a) in b.args.iter().enumerate() {
                            if i > 0 {
                                self.buf.push_str(sep);
                            }
                            self.expr_paren(a, false, e);
                        }
                    }
                }
                self.close();
            }
            Expr::Relabel(r) => {
                if r.relabelformat == CoercionForm::ImplicitCast && !showimplicit {
                    self.expr_paren(&r.arg, false, e);
                } else {
                    self.coercion(&r.arg, r.resulttype, r.resulttypmod, e);
                }
            }
            Expr::CoerceViaIO(c) => {
                if c.coerceformat == CoercionForm::ImplicitCast && !showimplicit {
                    self.expr_paren(&c.arg, false, e);
                } else {
                    self.coercion(&c.arg, c.resulttype, -1, e);
                }
            }
            Expr::ConvertRowtype(c) => {
                if c.convertformat == CoercionForm::ImplicitCast && !showimplicit {
                    self.expr_paren(&c.arg, false, e);
                } else {
                    self.coercion(&c.arg, c.resulttype, -1, e);
                }
            }
            Expr::ArrayCoerce(c) => {
                if c.coerceformat == CoercionForm::ImplicitCast && !showimplicit {
                    self.expr_paren(&c.arg, false, e);
                } else {
                    self.coercion(&c.arg, c.resulttype, c.resulttypmod, e);
                }
            }
            Expr::CoerceToDomain(c) => {
                if c.coercionformat == CoercionForm::ImplicitCast && !showimplicit {
                    self.expr(&c.arg, false);
                } else {
                    self.coercion(&c.arg, c.resulttype, c.resulttypmod, e);
                }
            }
            // `old.*` / `new.*`: a row of all the target's columns
            Expr::Returning(_) if let Some(v) = returning_whole_row(e) => {
                self.variable(&v, false);
            }
            Expr::Returning(r) => self.expr(&r.retexpr, showimplicit),
            Expr::Collate(c) => {
                self.open();
                self.expr_paren(&c.arg, showimplicit, e);
                let n = generate_collation_name(self.cat(), self.io.sp, c.coll_oid);
                let _ = write!(self.buf, " COLLATE {n}");
                self.close();
            }
            Expr::Case(c) => {
                self.keyword("CASE", 0, PRETTYINDENT_VAR, 0);
                if let Some(a) = &c.arg {
                    self.buf.push(' ');
                    self.expr(a, true);
                }
                for w in &c.args {
                    let mut test = &w.expr;
                    if c.arg.is_some()
                        && let Expr::Op(o) = test
                        && o.args.len() == 2
                        && matches!(strip_implicit(&o.args[0]), Expr::CaseTest(_))
                    {
                        test = &o.args[1];
                    }
                    if !self.pretty.indent {
                        self.buf.push(' ');
                    }
                    self.keyword("WHEN ", 0, 0, 0);
                    self.expr(test, false);
                    self.buf.push_str(" THEN ");
                    self.expr(&w.result, true);
                }
                if !self.pretty.indent {
                    self.buf.push(' ');
                }
                self.keyword("ELSE ", 0, 0, 0);
                self.expr(&c.defresult, true);
                if !self.pretty.indent {
                    self.buf.push(' ');
                }
                self.keyword("END", -PRETTYINDENT_VAR, 0, 0);
            }
            Expr::CaseTest(_) => self.buf.push_str("CASE_TEST_EXPR"),
            Expr::Array(a) => {
                self.buf.push_str("ARRAY[");
                self.list(&a.elements);
                self.buf.push(']');
                if a.elements.is_empty() {
                    let _ = write!(self.buf, "::{}", self.type_name(a.array_typeid, -1));
                }
            }
            Expr::Coalesce(c) if c.syn.0 > 0 && self.join_column(c.syn).is_some() => {}
            Expr::Coalesce(c) => {
                self.buf.push_str("COALESCE(");
                self.list(&c.args);
                self.buf.push(')');
            }
            Expr::MinMax(m) => {
                self.buf.push_str(if m.op == MinMaxOp::IsGreatest {
                    "GREATEST("
                } else {
                    "LEAST("
                });
                self.list(&m.args);
                self.buf.push(')');
            }
            // ruleutils.c T_FieldStore: only the new values
            Expr::FieldStore(f) => {
                let many = f.newvals.len() != 1;
                if many {
                    self.buf.push_str("ROW(");
                }
                self.list(&f.newvals);
                if many {
                    self.buf.push(')');
                }
            }
            // `t.*` (the analyzer makes a whole-row Var a typed ROW of its columns)
            Expr::Row(r) if let Some(v) = whole_row_var(r) => {
                // a partition's whole-row Var converted to the parent's type
                // (stock: ConvertRowtypeExpr over the Var of the child's type)
                let child = self.whole_row_child(&v, r.row_typeid);
                if child.is_some() {
                    self.buf.push('(');
                }
                self.variable(&v, false);
                if child.is_some() {
                    let _ = write!(self.buf, ")::{}", self.type_name(r.row_typeid, -1));
                }
            }
            Expr::Row(r) => {
                self.buf.push_str("ROW(");
                self.list_toplevel(&r.args, true);
                self.buf.push(')');
                if r.row_format == CoercionForm::ExplicitCast && r.row_typeid != 2249 {
                    let _ = write!(self.buf, "::{}", self.type_name(r.row_typeid, -1));
                }
            }
            Expr::RowCompare(r) => {
                self.buf.push_str("(ROW(");
                self.list_toplevel(&r.largs, true);
                let _ = write!(self.buf, ") {} ROW(", self.op_name(r.opnos[0]));
                self.list_toplevel(&r.rargs, true);
                self.buf.push_str("))");
            }
            Expr::SubscriptingRef(s) => {
                let need = !matches!(s.refexpr, Expr::Var(_) | Expr::FieldSelect(_));
                if need {
                    self.buf.push('(');
                }
                self.expr(&s.refexpr, showimplicit);
                if need {
                    self.buf.push(')');
                }
                self.subscripts(s);
            }
            Expr::NullTest(n) => {
                self.open();
                self.expr_paren(&n.arg, true, e);
                // matches ruleutils.c get_rule_expr T_NullTest
                let t = n.arg.typ();
                let rowtype = t == catalog::pseudo::RECORD
                    || self
                        .cat()
                        .typ(self.cat().base_type(t))
                        .is_some_and(|t| t.typrelid != 0);
                self.buf
                    .push_str(match (n.nulltesttype, n.argisrow || !rowtype) {
                        (NullTestType::IsNull, true) => " IS NULL",
                        (NullTestType::IsNotNull, true) => " IS NOT NULL",
                        (NullTestType::IsNull, false) => " IS NOT DISTINCT FROM NULL",
                        (NullTestType::IsNotNull, false) => " IS DISTINCT FROM NULL",
                    });
                self.close();
            }
            Expr::BooleanTest(b) => {
                self.open();
                self.expr_paren(&b.arg, false, e);
                self.buf.push_str(match b.booltesttype {
                    BoolTestType::IsTrue => " IS TRUE",
                    BoolTestType::IsNotTrue => " IS NOT TRUE",
                    BoolTestType::IsFalse => " IS FALSE",
                    BoolTestType::IsNotFalse => " IS NOT FALSE",
                    BoolTestType::IsUnknown => " IS UNKNOWN",
                    BoolTestType::IsNotUnknown => " IS NOT UNKNOWN",
                });
                self.close();
            }
            Expr::CoerceToDomainValue(_) => self.buf.push_str("VALUE"),
            Expr::SqlValueFunction(s) => {
                use parser::ast::SqlValueFunctionOp as S;
                let m = s.typmod;
                let _ = match s.op {
                    S::CurrentDate => write!(self.buf, "CURRENT_DATE"),
                    S::CurrentTime => write!(self.buf, "CURRENT_TIME"),
                    S::CurrentTimeN => write!(self.buf, "CURRENT_TIME({m})"),
                    S::CurrentTimestamp => write!(self.buf, "CURRENT_TIMESTAMP"),
                    S::CurrentTimestampN => write!(self.buf, "CURRENT_TIMESTAMP({m})"),
                    S::Localtime => write!(self.buf, "LOCALTIME"),
                    S::LocaltimeN => write!(self.buf, "LOCALTIME({m})"),
                    S::Localtimestamp => write!(self.buf, "LOCALTIMESTAMP"),
                    S::LocaltimestampN => write!(self.buf, "LOCALTIMESTAMP({m})"),
                    S::CurrentRole => write!(self.buf, "CURRENT_ROLE"),
                    S::CurrentUser => write!(self.buf, "CURRENT_USER"),
                    S::User => write!(self.buf, "USER"),
                    S::SessionUser => write!(self.buf, "SESSION_USER"),
                    S::CurrentCatalog => write!(self.buf, "CURRENT_CATALOG"),
                    _ => write!(self.buf, "CURRENT_SCHEMA"),
                };
            }
            // the DEFAULT marker (SetToDefault) of a multi-row VALUES
            Expr::NextValue(n) if n.seqid == 0 => self.buf.push_str("DEFAULT"),
            Expr::NextValue(n) => {
                let cat = self.cat();
                let name = cat.rel(n.seqid).map_or_else(
                    || "???".to_string(),
                    |r| {
                        let nsp = (!cat.relation_is_visible(self.io.sp, r.oid))
                            .then(|| self.nsp_name(r.relnamespace));
                        quote_qualified(nsp, &r.relname)
                    },
                );
                self.buf.push_str("nextval(");
                self.constant_text(&name);
                self.buf.push(')');
            }
            Expr::Param(p) => {
                // get_parameter: only external parameters are named.
                if p.paramkind == ParamKind::Extern {
                    let named = self.funcargs.as_ref().and_then(|(f, a)| {
                        a.get(p.paramid.wrapping_sub(1))
                            .and_then(|n| n.as_deref())
                            .map(|n| (f.clone(), n))
                    });
                    match named {
                        Some((f, n)) => {
                            // qualified if any query level has range tables
                            if self.ns.iter().any(|n| !n.names.is_empty()) {
                                self.buf.push_str(&quote(&f));
                                self.buf.push('.');
                            }
                            self.buf.push_str(&quote(n));
                        }
                        None => {
                            let _ = write!(self.buf, "${}", p.paramid);
                        }
                    }
                } else {
                    self.buf.push_str("???");
                }
            }
            Expr::Aggref(a) => self.aggref(a),
            Expr::GroupingFunc(g) => {
                self.buf.push_str("GROUPING(");
                self.list(&g.args);
                self.buf.push(')');
            }
            Expr::WindowFunc(w) => self.window_func(w),
            Expr::SubLink(s) => self.sublink(e, s),
            Expr::MergeSupportFunc(_) => self.buf.push_str("MERGE_ACTION()"),
            Expr::CurrentOf(c) if c.cursor_param > 0 => {
                self.buf
                    .push_str(&format!("CURRENT OF ${}", c.cursor_param));
            }
            Expr::CurrentOf(c) => {
                self.buf.push_str("CURRENT OF ");
                self.buf.push_str(&quote(&c.cursor_name));
            }
            Expr::JsonValueExpr(j) => {
                self.expr(&j.raw_expr, false);
                self.buf.push_str(&crate::jsondeparse::format(&j.format));
            }
            Expr::JsonConstructor(c) => self.json_constructor(c),
            Expr::JsonExpr(j) => self.json_expr(j, showimplicit),
            Expr::XmlExpr(x) => self.xml_expr(x, e),
            Expr::JsonIsPredicate(p) => {
                if !self.pretty.paren {
                    self.buf.push('(');
                }
                self.expr_paren(&p.expr, true, e);
                self.buf.push_str(&crate::jsondeparse::is_json_suffix(
                    p.item_type,
                    p.unique_keys,
                ));
                if !self.pretty.paren {
                    self.buf.push(')');
                }
            }
            Expr::FieldSelect(fs) => {
                let need = !matches!(fs.arg, Expr::SubscriptingRef(_) | Expr::FieldSelect(_));
                if need {
                    self.buf.push('(');
                }
                self.expr(&fs.arg, true);
                if need {
                    self.buf.push(')');
                }
                let name = self.field_name(&fs.arg, fs.fieldnum as usize, 0);
                let _ = write!(self.buf, ".{}", quote(&name));
            }
            Expr::SubPlan(_) => self.buf.push_str("???"),
        }
    }

    /// `simple_quote_literal`.
    fn constant_text(&mut self, s: &str) {
        self.buf.push('\'');
        for ch in s.chars() {
            if ch == '\'' {
                self.buf.push(ch);
            }
            self.buf.push(ch);
        }
        self.buf.push('\'');
    }
}

/// `deparse_expression_pretty` over relation `rel` (0: none).
pub(crate) fn deparse_expression(io: &IoCx, e: &Expr, rel: Oid, pretty: Pretty) -> String {
    let mut d = Dp::new(io, pretty);
    if rel != 0 {
        d.ns.push(relation_ns(io.cat, rel));
    }
    d.expr(e, false);
    d.buf
}

/// `looks_like_function`.
fn looks_like_function(e: &Expr) -> bool {
    match e {
        Expr::Func(f) => match f.funcformat {
            CoercionForm::ExplicitCall => true,
            // get_func_sql_syntax prints AT TIME ZONE, AT LOCAL, OVERLAPS and
            // IS NORMALIZED in forms func_expr_windowless doesn't accept
            CoercionForm::SqlSyntax => !matches!(
                f.funcid,
                1026 | 1159 | 6334 | 2037 | 2038 | 6336 | 2069 | 2070 | 6335 // timezone
                    | 1271 | 1304..=1311 | 2041..=2044 // overlaps
                    | 4351 // is_normalized
            ),
            _ => false,
        },
        Expr::Coalesce(_)
        | Expr::JsonConstructor(_)
        | Expr::MinMax(_)
        | Expr::SqlValueFunction(_)
        | Expr::NextValue(_)
        | Expr::Aggref(_)
        | Expr::WindowFunc(_) => true,
        Expr::Op(o) => o.kind == OpKind::NullIf,
        Expr::XmlExpr(x) => x.op != parser::ast::XmlExprOp::Document,
        _ => false,
    }
}

/// How [`deparse_xml_expr`] wants an argument printed: `get_rule_expr`
/// with showimplicit, or `get_rule_expr_paren`.
pub(crate) enum XmlArg {
    Expr(bool),
    Paren,
}

/// matches src/backend/utils/adt/ruleutils.c get_rule_expr T_XmlExpr; `arg`
/// prints an argument, `type_name` is XMLSERIALIZE's target type.
pub(crate) fn deparse_xml_expr(
    buf: &mut String,
    x: &crate::nodes::XmlExpr,
    pretty_paren: bool,
    type_name: &str,
    arg: &mut dyn FnMut(&mut String, &Expr, XmlArg),
) {
    use parser::ast::{XmlExprOp as O, XmlOptionType};
    buf.push_str(match x.op {
        O::Concat => "XMLCONCAT(",
        O::Element => "XMLELEMENT(",
        O::Forest => "XMLFOREST(",
        O::Parse => "XMLPARSE(",
        O::Pi => "XMLPI(",
        O::Root => "XMLROOT(",
        O::Serialize => "XMLSERIALIZE(",
        // postfix test, like IS NULL: not self-delimiting
        O::Document if !pretty_paren => "(",
        O::Document => "",
    });
    if matches!(x.op, O::Parse | O::Serialize) {
        buf.push_str(if x.xmloption == XmlOptionType::Document {
            "DOCUMENT "
        } else {
            "CONTENT "
        });
    }
    let mut needcomma = false;
    if let Some(n) = &x.name {
        buf.push_str("NAME ");
        buf.push_str(&quote(&xml_name_to_sql(n)));
        needcomma = true;
    }
    if !x.arg_names.is_empty() {
        if x.op != O::Forest {
            if needcomma {
                buf.push_str(", ");
            }
            buf.push_str("XMLATTRIBUTES(");
            needcomma = false;
        }
        for (a, n) in x.named_args().iter().zip(&x.arg_names) {
            if needcomma {
                buf.push_str(", ");
            }
            arg(buf, a, XmlArg::Expr(true));
            buf.push_str(" AS ");
            buf.push_str(&quote(&xml_name_to_sql(n)));
            needcomma = true;
        }
        if x.op != O::Forest {
            buf.push(')');
        }
    }
    let args = x.plain_args();
    if !args.is_empty() {
        if needcomma {
            buf.push_str(", ");
        }
        match x.op {
            O::Parse => {
                arg(buf, &args[0], XmlArg::Expr(true));
                let preserve = matches!(&args[1], Expr::Const(c)
                    if c.value.as_ref().is_some_and(|d| d.as_bool()));
                buf.push_str(if preserve {
                    " PRESERVE WHITESPACE"
                } else {
                    " STRIP WHITESPACE"
                });
            }
            O::Root => {
                arg(buf, &args[0], XmlArg::Expr(true));
                buf.push_str(", VERSION ");
                match &args[1] {
                    Expr::Const(c) if c.value.is_none() => buf.push_str("NO VALUE"),
                    v => arg(buf, v, XmlArg::Expr(false)),
                }
                if let Expr::Const(c) = &args[2]
                    && let Some(v) = &c.value
                {
                    buf.push_str(match v.as_i32() {
                        0 => ", STANDALONE YES",
                        1 => ", STANDALONE NO",
                        2 => ", STANDALONE NO VALUE",
                        _ => "",
                    });
                }
            }
            O::Document => arg(buf, &args[0], XmlArg::Paren),
            _ => {
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        buf.push_str(", ");
                    }
                    arg(buf, a, XmlArg::Expr(true));
                }
            }
        }
    }
    if x.op == O::Serialize {
        buf.push_str(" AS ");
        buf.push_str(type_name);
        buf.push_str(if x.indent { " INDENT" } else { " NO INDENT" });
    }
    if x.op == O::Document {
        buf.push_str(" IS DOCUMENT");
        if !pretty_paren {
            buf.push(')');
        }
    } else {
        buf.push(')');
    }
}

/// `map_xml_name_to_sql_identifier` (only names of analyzed XmlExprs, so
/// only with the `xml` feature, reach it).
fn xml_name_to_sql(name: &str) -> String {
    #[cfg(feature = "xml")]
    return xml::map_xml_name_to_sql_identifier(name);
    #[cfg(not(feature = "xml"))]
    name.to_string()
}

/// `get_range_partbound_string`.
pub(crate) fn range_partbound_string(io: &IoCx, datums: &[PartitionRangeDatum]) -> String {
    let mut d = Dp::new(io, Pretty::flags(false));
    d.buf.push('(');
    for (i, x) in datums.iter().enumerate() {
        if i > 0 {
            d.buf.push_str(", ");
        }
        match (x.kind, &x.value) {
            (RANGE_MINVALUE, _) => d.buf.push_str("MINVALUE"),
            (RANGE_MAXVALUE, _) => d.buf.push_str("MAXVALUE"),
            (_, Some(c)) => d.constant(c, -1),
            _ => {}
        }
    }
    d.buf.push(')');
    d.buf
}

/// `get_rule_expr` of a `PartitionBoundSpec`.
pub(crate) fn partbound_def(io: &IoCx, spec: &PartitionBoundSpec) -> String {
    if spec.is_default {
        return "DEFAULT".into();
    }
    match spec.strategy {
        b'h' => format!(
            "FOR VALUES WITH (modulus {}, remainder {})",
            spec.modulus, spec.remainder
        ),
        b'l' => {
            let mut d = Dp::new(io, Pretty::flags(false));
            d.buf.push_str("FOR VALUES IN (");
            for (i, c) in spec.listdatums.iter().enumerate() {
                if i > 0 {
                    d.buf.push_str(", ");
                }
                d.constant(c, -1);
            }
            d.buf.push(')');
            d.buf
        }
        _ => format!(
            "FOR VALUES FROM {} TO {}",
            range_partbound_string(io, &spec.lowerdatums),
            range_partbound_string(io, &spec.upperdatums)
        ),
    }
}

/// `get_opclass_name`: ` name` unless `opc` is the default for `typ`.
fn opclass_name(io: &IoCx, opc: Oid, typ: Oid, buf: &mut String) -> Result<()> {
    let cat = io.cat;
    if let Some(oc) = cat.opclass(opc)
        && cat.default_opclass(typ, oc.opcmethod)? != Some(opc)
    {
        if oc.opcnamespace == PG_CATALOG_NSP || io.sp.path.contains(&oc.opcnamespace) {
            let _ = write!(buf, " {}", quote(&oc.opcname));
        } else {
            let n = cat
                .namespace(oc.opcnamespace)
                .map_or("", |n| n.nspname.as_str());
            let _ = write!(buf, " {}.{}", quote(n), quote(&oc.opcname));
        }
    }
    Ok(())
}

/// `pg_get_partkeydef_worker`.
pub(crate) fn get_partkeydef(
    io: &IoCx,
    relid: Oid,
    attrs_only: bool,
    pretty: Pretty,
) -> Result<Option<String>> {
    let cat = io.cat;
    let Some(p) = cat.partitioned_table(relid) else {
        return Ok(None);
    };
    let exprs = match &p.partexprs {
        Some(s) => crate::nodes::read::string_to_list(s)?,
        None => Vec::new(),
    };
    let mut exprs = exprs.iter();
    let mut buf = String::new();
    if !attrs_only {
        buf.push_str(match p.partstrat {
            b'h' => "HASH",
            b'l' => "LIST",
            _ => "RANGE",
        });
        buf.push_str(" (");
    }
    for keyno in 0..p.partnatts as usize {
        if keyno > 0 {
            buf.push_str(", ");
        }
        let attnum = p.partattrs[keyno];
        let (keytype, keycoll);
        if attnum != 0 {
            let Some(a) = cat.attribute(relid, attnum) else {
                return Ok(None);
            };
            buf.push_str(&quote(&a.attname));
            keytype = a.atttypid;
            keycoll = a.attcollation;
        } else {
            let Some(k) = exprs.next() else {
                return Ok(None);
            };
            let s = deparse_expression(io, k, relid, pretty);
            if looks_like_function(k) {
                buf.push_str(&s);
            } else {
                let _ = write!(buf, "({s})");
            }
            keytype = k.typ();
            keycoll = k.collation();
        }
        let partcoll = p.partcollation[keyno];
        if !attrs_only && partcoll != 0 && partcoll != keycoll {
            let _ = write!(
                buf,
                " COLLATE {}",
                generate_collation_name(cat, io.sp, partcoll)
            );
        }
        if !attrs_only {
            opclass_name(io, p.partclass[keyno], keytype, &mut buf)?;
        }
    }
    if !attrs_only {
        buf.push(')');
    }
    Ok(Some(buf))
}

/// `pg_get_partkeydef_columns(relid, true)`.
pub(crate) fn partkey_columns(io: &IoCx, relid: Oid) -> String {
    get_partkeydef(io, relid, true, Pretty::flags(true))
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// `pg_get_partition_constraintdef`.
fn get_partition_constraintdef(io: &IoCx, relid: Oid) -> Result<Option<String>> {
    if io.cat.rel(relid).is_none_or(|r| !r.relispartition) {
        return Ok(None);
    }
    let q = crate::partition::partition_qual(io.cat, relid)?;
    if q.is_empty() {
        return Ok(None);
    }
    let e = crate::partition::ands_explicit(q);
    Ok(Some(deparse_expression(
        io,
        &e,
        relid,
        Pretty::flags(false),
    )))
}

/// `check_rel_can_be_partition`: a partition, or a partitioned table or
/// index.
fn can_be_partition(cat: &CatalogSnapshot, relid: Oid) -> bool {
    cat.rel(relid)
        .is_some_and(|r| r.relispartition || matches!(r.relkind, b'p' | b'I'))
}

/// `pg_get_expr_worker`: the text is a stored node tree (an expression or
/// a list of them).
pub(crate) fn get_expr(
    io: &IoCx,
    text: &str,
    relid: Oid,
    pretty: Pretty,
) -> Result<Option<String>> {
    if relid != 0 && io.cat.rel(relid).is_none() {
        return Ok(None);
    }
    if text.starts_with("{PARTITIONBOUNDSPEC") {
        let b = crate::nodes::read::string_to_partbound(text)?;
        return Ok(Some(partbound_def(io, &b)));
    }
    let es = if text.trim_start().starts_with('(') {
        crate::nodes::read::string_to_list(text)?
    } else {
        vec![crate::nodes::read::string_to_node(text)?]
    };
    Ok(Some(
        es.iter()
            .map(|e| deparse_expression(io, e, relid, pretty))
            .collect::<Vec<_>>()
            .join(", "),
    ))
}

/// `pg_get_indexdef_worker`, without exclusion constraints, reloptions,
/// tablespaces and attoptions. `colno` 0 = whole index; otherwise just
/// that column (1-based).
pub(crate) fn get_indexdef(
    io: &IoCx,
    indexrelid: Oid,
    colno: i32,
    attrs_only: bool,
    pretty: Pretty,
) -> Result<Option<String>> {
    get_indexdef_worker(io, indexrelid, colno, attrs_only, pretty, None, false)
}

/// `pg_get_indexdef_string`: the CREATE INDEX command ALTER TYPE runs
/// again (a partitioned index without ONLY: it recurses).
pub(crate) fn get_indexdef_string(io: &IoCx, indexrelid: Oid) -> Result<Option<String>> {
    let p = Pretty {
        paren: false,
        indent: false,
        schema: false,
    };
    get_indexdef_worker(io, indexrelid, 0, false, p, None, true)
}

/// `generate_operator_name` for an operator on `typ` both sides.
fn index_op_name(io: &IoCx, opno: Oid) -> String {
    let cat = io.cat;
    let Some(o) = cat.oper(opno) else {
        return "???".into();
    };
    if o.oprnamespace == PG_CATALOG_NSP || io.sp.path.contains(&o.oprnamespace) {
        o.oprname.clone()
    } else {
        let n = cat
            .namespace(o.oprnamespace)
            .map_or("???", |n| n.nspname.as_str());
        format!("OPERATOR({}.{})", quote(n), o.oprname)
    }
}

/// `pg_get_indexdef_worker`; `exclude`: an exclusion constraint's
/// operators (the EXCLUDE clause is printed).
fn get_indexdef_worker(
    io: &IoCx,
    indexrelid: Oid,
    colno: i32,
    attrs_only: bool,
    pretty: Pretty,
    exclude: Option<&[Oid]>,
    inherits: bool,
) -> Result<Option<String>> {
    let cat = io.cat;
    let (Some(idx), Some(idxrel)) = (cat.index(indexrelid), cat.rel(indexrelid)) else {
        return Ok(None);
    };
    let Some(am) = cat.am(idxrel.relam) else {
        return Ok(None);
    };
    let Some(tbl) = cat.rel(idx.indrelid) else {
        return Ok(None);
    };
    let exprs = match &idx.indexprs {
        Some(s) => crate::nodes::read::string_to_list(s)?,
        None => Vec::new(),
    };
    let mut exprs = exprs.iter();
    let mut buf = String::new();
    if !attrs_only && exclude.is_some() {
        let _ = write!(buf, "EXCLUDE USING {} (", quote(&am.amname));
    } else if !attrs_only {
        let nsp = cat
            .namespace(tbl.relnamespace)
            .map_or("", |n| n.nspname.as_str());
        // PRETTYFLAG_SCHEMA: generate_relation_name, else qualified
        let table = if pretty.schema && cat.relation_is_visible(io.sp, idx.indrelid) {
            quote(&tbl.relname)
        } else {
            format!("{}.{}", quote(nsp), quote(&tbl.relname))
        };
        let _ = write!(
            buf,
            "CREATE {}INDEX {} ON {}{} USING {} (",
            if idx.indisunique { "UNIQUE " } else { "" },
            quote(&idxrel.relname),
            if idxrel.relkind == b'I' && !inherits {
                "ONLY "
            } else {
                ""
            },
            table,
            quote(&am.amname)
        );
    }
    let mut sep = "";
    for keyno in 0..idx.indnatts as usize {
        let attnum = idx.indkey[keyno];
        if colno == 0 && keyno == idx.indnkeyatts as usize {
            buf.push_str(") INCLUDE (");
            sep = "";
        }
        if colno == 0 {
            buf.push_str(sep);
        }
        sep = ", ";
        let show = colno == 0 || colno as usize == keyno + 1;
        let (keytype, keycoll);
        if attnum != 0 {
            let Some(a) = cat.attribute(idx.indrelid, attnum) else {
                return Ok(None);
            };
            if show {
                buf.push_str(&quote(&a.attname));
            }
            keytype = a.atttypid;
            keycoll = a.attcollation;
        } else {
            let Some(k) = exprs.next() else {
                return Ok(None);
            };
            let s = deparse_expression(io, k, idx.indrelid, pretty);
            if show {
                if looks_like_function(k) {
                    buf.push_str(&s);
                } else {
                    let _ = write!(buf, "({s})");
                }
            }
            keytype = k.typ();
            keycoll = k.collation();
        }
        if !attrs_only && keyno < idx.indnkeyatts as usize && show {
            let opt = idx.indoption[keyno];
            let indcoll = idx.indcollation[keyno];
            if indcoll != 0 && indcoll != keycoll {
                let _ = write!(
                    buf,
                    " COLLATE {}",
                    generate_collation_name(cat, io.sp, indcoll)
                );
            }
            // get_opclass_name (always, with options)
            let opc = idx.indclass[keyno];
            let attopts = cat
                .columns(indexrelid)
                .get(keyno)
                .and_then(|a| a.attoptions.clone())
                .filter(|o| !o.is_empty());
            if let Some(oc) = cat.opclass(opc)
                && (attopts.is_some() || cat.default_opclass(keytype, oc.opcmethod)? != Some(opc))
            {
                if oc.opcnamespace == PG_CATALOG_NSP || io.sp.path.contains(&oc.opcnamespace) {
                    let _ = write!(buf, " {}", quote(&oc.opcname));
                } else {
                    let n = cat
                        .namespace(oc.opcnamespace)
                        .map_or("", |n| n.nspname.as_str());
                    let _ = write!(buf, " {}.{}", quote(n), quote(&oc.opcname));
                }
            }
            if let Some(o) = &attopts {
                let _ = write!(buf, " ({})", flatten_reloptions(o));
            }
            // amcanorder: btree only here
            if am.amname == "btree" {
                if opt & 1 != 0 {
                    buf.push_str(" DESC");
                    if opt & 2 == 0 {
                        buf.push_str(" NULLS LAST");
                    }
                } else if opt & 2 != 0 {
                    buf.push_str(" NULLS FIRST");
                }
            }
            if let Some(ops) = exclude {
                let _ = write!(buf, " WITH {}", index_op_name(io, ops[keyno]));
            }
        }
    }
    if !attrs_only {
        buf.push(')');
        if idx.indnullsnotdistinct {
            buf.push_str(" NULLS NOT DISTINCT");
        }
        if let Some(opts) = &idxrel.reloptions {
            let _ = write!(buf, " WITH ({})", flatten_reloptions(opts));
        }
        if let Some(p) = &idx.indpred {
            let node = crate::nodes::read::string_to_node(p)?;
            let s = deparse_expression(io, &node, idx.indrelid, pretty);
            if exclude.is_some() {
                let _ = write!(buf, " WHERE ({s})");
            } else {
                let _ = write!(buf, " WHERE {s}");
            }
        }
    }
    Ok(Some(buf))
}

/// `pg_get_statisticsobj_worker`.
pub(crate) fn get_statisticsobjdef(
    io: &IoCx,
    statextid: Oid,
    columns_only: bool,
) -> Result<Option<String>> {
    let cat = io.cat;
    let Some(st) = cat.statext(statextid) else {
        return Ok(None);
    };
    let exprs = match &st.stxexprs {
        Some(s) => crate::nodes::read::string_to_list(s)?,
        None => Vec::new(),
    };
    let ncolumns = st.stxkeys.len() + exprs.len();
    let mut buf = String::new();
    if !columns_only {
        let nsp = cat.namespace(st.stxnamespace).map(|n| {
            if n.nspname.starts_with("pg_temp_") {
                "pg_temp"
            } else {
                n.nspname.as_str()
            }
        });
        let _ = write!(
            buf,
            "CREATE STATISTICS {}",
            quote_qualified(nsp, &st.stxname)
        );
        let has = |k: u8| st.stxkind.contains(&k);
        let (nd, dep, mcv) = (has(b'd'), has(b'f'), has(b'm'));
        if (!nd || !dep || !mcv) && ncolumns > 1 {
            let kinds: Vec<&str> = [(nd, "ndistinct"), (dep, "dependencies"), (mcv, "mcv")]
                .iter()
                .filter(|k| k.0)
                .map(|k| k.1)
                .collect();
            let _ = write!(buf, " ({})", kinds.join(", "));
        }
        buf.push_str(" ON ");
    }
    let mut colno = 0;
    for &k in &st.stxkeys {
        if colno > 0 {
            buf.push_str(", ");
        }
        let a = cat
            .attribute(st.stxrelid, k)
            .map_or("???", |a| a.attname.as_str());
        buf.push_str(&quote(a));
        colno += 1;
    }
    let pretty = Pretty {
        paren: true,
        indent: false,
        schema: false,
    };
    for e in &exprs {
        let s = deparse_expression(io, e, st.stxrelid, pretty);
        if colno > 0 {
            buf.push_str(", ");
        }
        if looks_like_function(e) {
            buf.push_str(&s);
        } else {
            let _ = write!(buf, "({s})");
        }
        colno += 1;
    }
    if !columns_only {
        let r = cat.rel(st.stxrelid);
        let nsp = (r.filter(|_| !cat.relation_is_visible(io.sp, st.stxrelid)))
            .and_then(|r| cat.namespace(r.relnamespace))
            .map(|n| match n.nspname.starts_with("pg_temp_") {
                true => "pg_temp".to_string(),
                false => n.nspname.clone(),
            });
        let _ = write!(
            buf,
            " FROM {}",
            quote_qualified(nsp.as_deref(), r.map_or("???", |r| r.relname.as_str()))
        );
    }
    Ok(Some(buf))
}

/// `pg_get_statisticsobjdef_expressions`.
pub(crate) fn get_statisticsobjdef_expressions(io: &IoCx, statextid: Oid) -> Result<Option<Datum>> {
    let Some(st) = io.cat.statext(statextid) else {
        return Ok(None);
    };
    let Some(s) = &st.stxexprs else {
        return Ok(None);
    };
    let pretty = Pretty {
        paren: false,
        indent: true,
        schema: false,
    };
    let items: Vec<Datum> = crate::nodes::read::string_to_list(s)?
        .iter()
        .map(|e| Datum::from_bytes(deparse_expression(io, e, st.stxrelid, pretty).as_bytes()))
        .collect();
    Ok(Some(catalog::make_array(25, 1, &items, -1, b'i')))
}

/// `flatten_reloptions`: `name=value` pairs, the value quoted unless it is
/// a plain identifier-like word.
fn flatten_reloptions(opts: &[String]) -> String {
    opts.iter()
        .map(|o| {
            let (k, v) = o.split_once('=').unwrap_or((o, ""));
            // get_reloptions: bare only when quote_identifier leaves it
            let simple = quote(v) == v;
            let mut s = format!("{}=", quote(k));
            if simple {
                s.push_str(v);
            } else {
                s.push('\'');
                for ch in v.chars() {
                    if ch == '\'' {
                        s.push(ch);
                    }
                    s.push(ch);
                }
                s.push('\'');
            }
            s
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `pg_get_constraintdef_worker` for CHECK, NOT NULL, PRIMARY KEY and
/// UNIQUE.
pub(crate) fn get_constraintdef(
    io: &IoCx,
    conoid: Oid,
    full: bool,
    pretty: Pretty,
) -> Result<Option<String>> {
    let cat = io.cat;
    let Some(con) = cat.constraint(conoid) else {
        return Ok(None);
    };
    let mut buf = String::new();
    let relname = |relid: Oid| {
        let r = cat.rel(relid);
        quote_qualified(
            r.and_then(|r| cat.namespace(r.relnamespace))
                .map(|n| n.nspname.as_str()),
            r.map_or("???", |r| r.relname.as_str()),
        )
    };
    if full {
        let _ = write!(
            buf,
            "ALTER TABLE {} ADD CONSTRAINT {} ",
            relname(con.conrelid),
            quote(&con.conname)
        );
    }
    let cols = |keys: &[i16]| {
        keys.iter()
            .map(|&k| {
                quote(
                    cat.attribute(con.conrelid, k)
                        .map_or("???", |a| a.attname.as_str()),
                )
            })
            .collect::<Vec<_>>()
    };
    match con.contype {
        b'p' | b'u' => {
            buf.push_str(if con.contype == b'p' {
                "PRIMARY KEY "
            } else {
                "UNIQUE "
            });
            let idx = cat.index(con.conindid);
            if con.contype == b'u' && idx.is_some_and(|i| i.indnullsnotdistinct) {
                buf.push_str("NULLS NOT DISTINCT ");
            }
            let keys = con.conkey.clone().unwrap_or_default();
            let _ = write!(
                buf,
                "({}{})",
                cols(&keys).join(", "),
                if con.conperiod {
                    " WITHOUT OVERLAPS"
                } else {
                    ""
                }
            );
            if let Some(i) = idx
                && i.indnatts as usize > keys.len()
            {
                let _ = write!(
                    buf,
                    " INCLUDE ({})",
                    cols(&i.indkey[keys.len()..]).join(", ")
                );
            }
            if full
                && let Some(r) = cat.rel(con.conindid)
                && let Some(o) = &r.reloptions
            {
                let _ = write!(buf, " WITH ({})", flatten_reloptions(o));
            }
        }
        b'c' => {
            let e = crate::nodes::read::string_to_node(con.conbin.as_deref().unwrap_or(""))?;
            let s = deparse_expression(io, &e, con.conrelid, pretty);
            let _ = write!(
                buf,
                "CHECK ({s}){}",
                if con.connoinherit { " NO INHERIT" } else { "" }
            );
        }
        b'n' => {
            let keys = con.conkey.clone().unwrap_or_default();
            if con.conrelid == 0 {
                buf.push_str("NOT NULL");
            } else {
                let _ = write!(buf, "NOT NULL {}", cols(&keys).join(", "));
            }
            if con.connoinherit {
                buf.push_str(" NO INHERIT");
            }
        }
        b'f' => {
            let keys = con.conkey.clone().unwrap_or_default();
            let fkeys = con.confkey.clone().unwrap_or_default();
            let mut fcols: Vec<String> = (fkeys.iter())
                .map(|&k| {
                    quote(
                        cat.attribute(con.confrelid, k)
                            .map_or("???", |a| a.attname.as_str()),
                    )
                })
                .collect();
            let mut kcols = cols(&keys);
            // decompile_column_index_array's withPeriod
            if con.conperiod {
                for c in [kcols.last_mut(), fcols.last_mut()].into_iter().flatten() {
                    c.insert_str(0, "PERIOD ");
                }
            }
            // generate_relation_name
            let pk = cat.rel(con.confrelid);
            let nsp = pk
                .filter(|_| !cat.relation_is_visible(io.sp, con.confrelid))
                .and_then(|r| cat.namespace(r.relnamespace))
                .map(|n| match n.nspname.starts_with("pg_temp_") {
                    true => "pg_temp".to_string(),
                    false => n.nspname.clone(),
                });
            let _ = write!(
                buf,
                "FOREIGN KEY ({}) REFERENCES {}({})",
                kcols.join(", "),
                quote_qualified(nsp.as_deref(), pk.map_or("???", |r| r.relname.as_str())),
                fcols.join(", ")
            );
            match con.confmatchtype {
                b'f' => buf.push_str(" MATCH FULL"),
                b'p' => buf.push_str(" MATCH PARTIAL"),
                _ => {}
            }
            let action = |a: u8| match a {
                b'r' => Some("RESTRICT"),
                b'c' => Some("CASCADE"),
                b'n' => Some("SET NULL"),
                b'd' => Some("SET DEFAULT"),
                _ => None,
            };
            if let Some(a) = action(con.confupdtype) {
                let _ = write!(buf, " ON UPDATE {a}");
            }
            if let Some(a) = action(con.confdeltype) {
                let _ = write!(buf, " ON DELETE {a}");
            }
            if let Some(c) = con.confdelsetcols.as_ref().filter(|c| !c.is_empty()) {
                let _ = write!(buf, " ({})", cols(c).join(", "));
            }
        }
        b'x' => {
            let ops = con.conexclop.clone().unwrap_or_default();
            match get_indexdef_worker(io, con.conindid, 0, false, pretty, Some(&ops), false)? {
                Some(s) => buf.push_str(&s),
                None => return Ok(None),
            }
        }
        _ => return Ok(None),
    }
    if con.condeferrable {
        buf.push_str(" DEFERRABLE");
    }
    if con.condeferred {
        buf.push_str(" INITIALLY DEFERRED");
    }
    if !con.conenforced {
        buf.push_str(" NOT ENFORCED");
    } else if !con.convalidated {
        buf.push_str(" NOT VALID");
    }
    Ok(Some(buf))
}

fn text(d: &Option<Datum>) -> String {
    String::from_utf8_lossy(d.as_ref().unwrap().as_bytes()).into_owned()
}

fn reply(r: Result<Option<String>>) -> Result<Option<Datum>> {
    Ok(r?.map(|s| Datum::from_bytes(s.as_bytes())))
}

mod field;
mod funcdef;
mod names;
pub(crate) use names::suffixed;
mod query;

pub fn native(prosrc: &str) -> Option<crate::exec::funcs::Native> {
    use crate::exec::funcs::Native::Scalar;
    if let Some(f) = funcdef::native(prosrc) {
        return Some(f);
    }
    Some(match prosrc {
        // matches catalog/objectaddress.c pg_describe_object
        "pg_describe_object" => Scalar(|cx, a| {
            let (Some(c), Some(o), Some(sub)) = (&a[0], &a[1], &a[2]) else {
                return Ok(None);
            };
            let (class, obj) = (c.as_oid(), o.as_oid());
            let env = cx.io.env;
            let temp = env.and_then(|e| e.session.temp.get().map(|t| t.nsp));
            let addr = (class, obj, sub.as_i32());
            let exists = crate::objaddr_sql::exists(cx.io.cat, temp, env.map(|e| e.xact), addr);
            if !exists {
                return Ok(None);
            }
            if let Some(d) = crate::objaddr_sql::describe_x(cx.io.cat, env.map(|e| e.xact), addr) {
                return Ok(Some(Datum::from_bytes(d.as_bytes())));
            }
            let acx = crate::analyze::Cx {
                cat: cx.io.cat,
                sp: cx.io.sp,
                sql: "",
                dt: cx.io.dt,
                params: None,
                warnings: Default::default(),
                opened: Default::default(),
            };
            let m = crate::typecmds::describe(&acx, (class, obj, sub.as_i32()));
            Ok(Some(Datum::from_bytes(m.render().as_bytes())))
        }),
        "pg_get_expr" => Scalar(|cx, a| {
            if a[0].is_none() {
                return Ok(None);
            }
            let rel = a[1].as_ref().map_or(0, |d| d.as_oid());
            reply(get_expr(cx.io, &text(&a[0]), rel, Pretty::flags(false)))
        }),
        "pg_get_expr_ext" => Scalar(|cx, a| {
            if a[0].is_none() {
                return Ok(None);
            }
            let rel = a[1].as_ref().map_or(0, |d| d.as_oid());
            let p = Pretty::flags(a[2].as_ref().is_some_and(|d| d.as_bool()));
            reply(get_expr(cx.io, &text(&a[0]), rel, p))
        }),
        "pg_get_indexdef" => Scalar(|cx, a| {
            let Some(i) = &a[0] else { return Ok(None) };
            reply(get_indexdef(
                cx.io,
                i.as_oid(),
                0,
                false,
                Pretty::flags(false),
            ))
        }),
        "pg_get_indexdef_ext" => Scalar(move |cx, a| {
            let Some(i) = &a[0] else { return Ok(None) };
            let colno = a[1].as_ref().map_or(0, |d| d.as_i32());
            let p = Pretty::flags(a[2].as_ref().is_some_and(|d| d.as_bool()));
            reply(get_indexdef(cx.io, i.as_oid(), colno, colno != 0, p))
        }),
        "pg_get_constraintdef" => Scalar(|cx, a| {
            let Some(c) = &a[0] else { return Ok(None) };
            reply(get_constraintdef(
                cx.io,
                c.as_oid(),
                false,
                Pretty::flags(false),
            ))
        }),
        "pg_get_constraintdef_ext" => Scalar(|cx, a| {
            let Some(c) = &a[0] else { return Ok(None) };
            let p = Pretty::flags(a[1].as_ref().is_some_and(|d| d.as_bool()));
            reply(get_constraintdef(cx.io, c.as_oid(), false, p))
        }),
        "pg_get_viewdef" => Scalar(|cx, a| {
            let Some(r) = &a[0] else { return Ok(None) };
            reply(query::get_viewdef(
                cx.io,
                r.as_oid(),
                Pretty::flags(false),
                0,
            ))
        }),
        "pg_get_viewdef_ext" => Scalar(|cx, a| {
            let Some(r) = &a[0] else { return Ok(None) };
            let p = Pretty::flags(a[1].as_ref().is_some_and(|d| d.as_bool()));
            reply(query::get_viewdef(cx.io, r.as_oid(), p, 0))
        }),
        "pg_get_viewdef_wrap" => Scalar(|cx, a| {
            let Some(r) = &a[0] else { return Ok(None) };
            let wrap = a[1].as_ref().map_or(0, |d| d.as_i32());
            reply(query::get_viewdef(
                cx.io,
                r.as_oid(),
                Pretty::flags(true),
                wrap,
            ))
        }),
        "pg_get_viewdef_name" => Scalar(|cx, a| {
            if a[0].is_none() {
                return Ok(None);
            }
            let id = typeio::regclassin(cx.io, &text(&a[0]))?;
            reply(query::get_viewdef(cx.io, id, Pretty::flags(false), 0))
        }),
        "pg_get_viewdef_name_ext" => Scalar(|cx, a| {
            if a[0].is_none() {
                return Ok(None);
            }
            let id = typeio::regclassin(cx.io, &text(&a[0]))?;
            let p = Pretty::flags(a[1].as_ref().is_some_and(|d| d.as_bool()));
            reply(query::get_viewdef(cx.io, id, p, 0))
        }),
        "pg_get_triggerdef" => Scalar(|cx, a| {
            let Some(t) = &a[0] else { return Ok(None) };
            reply(query::get_triggerdef(cx.io, t.as_oid(), false))
        }),
        "pg_get_triggerdef_ext" => Scalar(|cx, a| {
            let Some(t) = &a[0] else { return Ok(None) };
            let p = a[1].as_ref().is_some_and(|d| d.as_bool());
            reply(query::get_triggerdef(cx.io, t.as_oid(), p))
        }),
        "pg_get_ruledef" => Scalar(|cx, a| {
            let Some(r) = &a[0] else { return Ok(None) };
            reply(query::get_ruledef(cx.io, r.as_oid(), Pretty::flags(false)))
        }),
        "pg_get_ruledef_ext" => Scalar(|cx, a| {
            let Some(r) = &a[0] else { return Ok(None) };
            let p = Pretty::flags(a[1].as_ref().is_some_and(|d| d.as_bool()));
            reply(query::get_ruledef(cx.io, r.as_oid(), p))
        }),
        // namespace.c pg_table_is_visible: found by its unqualified name.
        "pg_table_is_visible" => Scalar(|cx, a| {
            let Some(r) = &a[0] else { return Ok(None) };
            let id = r.as_oid();
            Ok(cx
                .io
                .cat
                .rel(id)
                .map(|_| Datum::from_bool(cx.io.cat.relation_is_visible(cx.io.sp, id))))
        }),
        // partitionfuncs.c pg_partition_ancestors: the relation, then its
        // ancestors.
        "pg_partition_ancestors" => crate::exec::funcs::Native::Set(|cx, a| {
            let cat = cx.io.cat;
            let id = a[0].as_ref().map(|d| d.as_oid());
            let rows: Vec<Result<Vec<Option<Datum>>>> = match id {
                Some(i) if can_be_partition(cat, i) => std::iter::once(i)
                    .chain(cat.partition_ancestors(i))
                    .map(|o| Ok(vec![Some(Datum::from_oid(o))]))
                    .collect(),
                _ => Vec::new(),
            };
            Ok(Box::new(rows.into_iter()))
        }),
        // partitionfuncs.c pg_partition_tree: (relid, parentrelid, isleaf, level).
        "pg_partition_tree" => crate::exec::funcs::Native::Set(|cx, a| {
            let cat = cx.io.cat;
            let id = a[0].as_ref().map(|d| d.as_oid());
            let rows: Vec<Result<Vec<Option<Datum>>>> = match id {
                Some(root) if can_be_partition(cat, root) => cat
                    .find_all_inheritors(root)
                    .into_iter()
                    .map(|o| {
                        let ancestors = cat.partition_ancestors(o);
                        let level = (ancestors.iter())
                            .position(|&p| p == root)
                            .map_or(0, |n| n + 1);
                        let leaf = cat
                            .rel(o)
                            .is_some_and(|r| !matches!(r.relkind, b'p' | b'I'));
                        Ok(vec![
                            Some(Datum::from_oid(o)),
                            ancestors.first().copied().map(Datum::from_oid),
                            Some(Datum::from_bool(leaf)),
                            Some(Datum::from_i32(level as i32)),
                        ])
                    })
                    .collect(),
                _ => Vec::new(),
            };
            Ok(Box::new(rows.into_iter()))
        }),
        "pg_get_partkeydef" => Scalar(|cx, a| {
            let Some(r) = &a[0] else { return Ok(None) };
            reply(get_partkeydef(
                cx.io,
                r.as_oid(),
                false,
                Pretty::flags(false),
            ))
        }),
        "pg_get_partition_constraintdef" => Scalar(|cx, a| {
            let Some(r) = &a[0] else { return Ok(None) };
            reply(get_partition_constraintdef(cx.io, r.as_oid()))
        }),
        "satisfies_hash_partition" => Scalar(crate::partition::satisfies_hash),
        "pg_get_statisticsobjdef" => Scalar(|cx, a| {
            let Some(r) = &a[0] else { return Ok(None) };
            reply(get_statisticsobjdef(cx.io, r.as_oid(), false))
        }),
        "pg_get_statisticsobjdef_columns" => Scalar(|cx, a| {
            let Some(r) = &a[0] else { return Ok(None) };
            reply(get_statisticsobjdef(cx.io, r.as_oid(), true))
        }),
        "pg_get_statisticsobjdef_expressions" => Scalar(|cx, a| {
            let Some(r) = &a[0] else { return Ok(None) };
            get_statisticsobjdef_expressions(cx.io, r.as_oid())
        }),
        // namespace.c pg_opclass_is_visible & co: found first by unqualified name.
        "pg_opclass_is_visible" => Scalar(|cx, a| {
            let cat = cx.io.cat;
            let Some(o) = a[0].as_ref().and_then(|d| cat.opclass(d.as_oid())) else {
                return Ok(None);
            };
            Ok(Some(Datum::from_bool(first_visible(cx, o.oid, |ns| {
                cat.opclass_by_name(o.opcmethod, &o.opcname, ns)
                    .map(|f| f.oid)
            }))))
        }),
        "pg_opfamily_is_visible" => Scalar(|cx, a| {
            let cat = cx.io.cat;
            let Some(o) = a[0].as_ref().and_then(|d| cat.opfamily(d.as_oid())) else {
                return Ok(None);
            };
            Ok(Some(Datum::from_bool(first_visible(cx, o.oid, |ns| {
                cat.opfamily_by_name(o.opfmethod, &o.opfname, ns)
                    .map(|f| f.oid)
            }))))
        }),
        "pg_conversion_is_visible" => Scalar(|cx, a| {
            let cat = cx.io.cat;
            let Some(o) = a[0].as_ref().and_then(|d| cat.conversion(d.as_oid())) else {
                return Ok(None);
            };
            Ok(Some(Datum::from_bool(first_visible(cx, o.oid, |ns| {
                cat.conversion_by_name(&o.conname, ns).map(|f| f.oid)
            }))))
        }),
        "pg_collation_is_visible" => Scalar(|cx, a| {
            let cat = cx.io.cat;
            let Some(o) = a[0].as_ref().and_then(|d| cat.collation(d.as_oid())) else {
                return Ok(None);
            };
            let enc = crate::collationcmds::encoding(cat);
            Ok(Some(Datum::from_bool(first_visible(cx, o.oid, |ns| {
                [enc, -1]
                    .iter()
                    .find_map(|&e| cat.collation_by_name(&o.collname, e, ns))
                    .map(|f| f.oid)
            }))))
        }),
        "pg_ts_parser_is_visible" => Scalar(|cx, a| {
            let cat = cx.io.cat;
            let Some((_, n)) = a[0].as_ref().and_then(|d| cat.ts_parser_name(d.as_oid())) else {
                return Ok(None);
            };
            let id = a[0].as_ref().unwrap().as_oid();
            Ok(Some(Datum::from_bool(
                cat.ts_parser_oid_by_names(cx.io.sp, &[n]).ok().flatten() == Some(id),
            )))
        }),
        "pg_ts_template_is_visible" => Scalar(|cx, a| {
            let cat = cx.io.cat;
            let Some((_, n)) = a[0].as_ref().and_then(|d| cat.ts_template_name(d.as_oid())) else {
                return Ok(None);
            };
            let id = a[0].as_ref().unwrap().as_oid();
            Ok(Some(Datum::from_bool(
                cat.ts_template_oid_by_names(cx.io.sp, &[n]).ok().flatten() == Some(id),
            )))
        }),
        "pg_ts_dict_is_visible" => Scalar(|cx, a| {
            let Some(d) = &a[0] else { return Ok(None) };
            let cat = cx.io.cat;
            Ok(cat
                .ts_dict_name(d.as_oid())
                .map(|_| Datum::from_bool(cat.ts_dict_is_visible(cx.io.sp, d.as_oid()))))
        }),
        "pg_ts_config_is_visible" => Scalar(|cx, a| {
            let Some(d) = &a[0] else { return Ok(None) };
            let cat = cx.io.cat;
            Ok(cat
                .ts_config_name(d.as_oid())
                .map(|_| Datum::from_bool(cat.ts_config_is_visible(cx.io.sp, d.as_oid()))))
        }),
        // namespace.c pg_statistics_obj_is_visible.
        "pg_statistics_obj_is_visible" => Scalar(|cx, a| {
            let Some(r) = &a[0] else { return Ok(None) };
            let cat = cx.io.cat;
            let Some(st) = cat.statext(r.as_oid()) else {
                return Ok(None);
            };
            let mut vis = false;
            for &ns in &cx.io.sp.path {
                if Some(ns) == cx.io.sp.temp {
                    continue;
                }
                if let Some(f) = cat.statext_by_name(&st.stxname, ns) {
                    vis = f.oid == st.oid;
                    break;
                }
            }
            Ok(Some(Datum::from_bool(vis)))
        }),
        // partitionfuncs.c pg_partition_root.
        "pg_partition_root" => Scalar(|cx, a| {
            let cat = cx.io.cat;
            let Some(r) = &a[0] else { return Ok(None) };
            let id = r.as_oid();
            if !can_be_partition(cat, id) {
                return Ok(None);
            }
            let root = cat.partition_ancestors(id).last().copied().unwrap_or(id);
            Ok(Some(Datum::from_oid(root)))
        }),
        _ => return None,
    })
}

/// The `*IsVisible` loop of namespace.c: the first search-path schema (not
/// the temp one) that has an object of that name must have `oid`.
fn first_visible(
    cx: &crate::exec::funcs::FnCx,
    oid: Oid,
    find: impl Fn(Oid) -> Option<Oid>,
) -> bool {
    (cx.io.sp.path.iter())
        .filter(|&&ns| Some(ns) != cx.io.sp.temp)
        .find_map(|&ns| find(ns))
        == Some(oid)
}

/// `old.*` / `new.*`: a row of all the target's columns.
fn returning_whole_row(e: &Expr) -> Option<Var> {
    let Expr::Returning(r) = e else { return None };
    let Expr::Row(row) = &r.retexpr else {
        return None;
    };
    let Some(Expr::Var(v)) = row.args.first() else {
        return None;
    };
    (v.varreturningtype != ReturningType::Default
        && row.args.iter().all(
            |a| matches!(a, Expr::Var(w) if w.varno == v.varno && w.varlevelsup == v.varlevelsup),
        ))
    .then(|| Var {
        varattno: 0,
        vartype: row.row_typeid,
        ..v.clone()
    })
}

/// A target list entry that is a whole-row Var upstream (printed with
/// its type, `get_variable`'s istoplevel).
fn top_whole_row(e: &Expr) -> Option<Var> {
    match e {
        Expr::Row(r) => whole_row_var(r),
        Expr::Returning(r) => returning_whole_row(e).or_else(|| match &r.retexpr {
            Expr::Row(row) => whole_row_var(row),
            _ => None,
        }),
        _ => None,
    }
}

/// `t.*`: the analyzer makes a whole-row Var a typed ROW of its columns; this is the Var back.
fn whole_row_var(r: &RowExpr) -> Option<Var> {
    // A whole-row Var of a record-typed entry (subquery, VALUES) keeps its
    // column names; ROW(...) has the invented f1, f2, ...
    let invented = |c: &[String]| {
        c.iter()
            .enumerate()
            .all(|(i, n)| *n == format!("f{}", i + 1))
    };
    if r.row_format != CoercionForm::ImplicitCast
        || (r.row_typeid == 2249 && (r.colnames.is_empty() || invented(&r.colnames)))
    {
        return None;
    }
    let Some(Expr::Var(v)) = r.args.first() else {
        return None;
    };
    let ok = v.varattno == 1
        && r.args.iter().enumerate().all(|(i, a)| match a {
            Expr::Var(w) => {
                w.varno == v.varno && w.varlevelsup == v.varlevelsup && w.varattno as usize == i + 1
            }
            Expr::Const(c) => c.value.is_none(),
            _ => false,
        });
    ok.then(|| Var {
        varattno: 0,
        vartype: r.row_typeid,
        ..v.clone()
    })
}
