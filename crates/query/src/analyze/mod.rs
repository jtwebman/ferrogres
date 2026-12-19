//! Parse analysis: raw parse tree → [`Query`]. Matches
//! src/backend/parser/analyze.c (statements) and the parse_*.c files, one
//! module each: `clause` (parse_clause.c), `coerce` (parse_coerce.c),
//! `expr` (parse_expr.c), `func` (parse_func.c, parse_oper.c), `relation`
//! (parse_relation.c), `target` (parse_target.c), `collate`
//! (parse_collate.c), `agg` (parse_agg.c: aggregates, GROUP BY, HAVING),
//! `sublink` (transformSubLink), `setop` (set operations), `cte`
//! (parse_cte.c). Nested queries see their outer levels through
//! `ParseState::parent` (varlevelsup, outer-level aggregates).
//! Column defaults are filled in here (the rewriter's job upstream,
//! rewriteHandler.c).
//!
//! Not here yet (each is a FEATURE_NOT_SUPPORTED error): parameters, named arguments, whole-row references, row
//! constructors (except `(a, b) IN/= (subquery)`), data-modifying WITH,
//! SEARCH/CYCLE, column definition lists, COLLATE
//! (collations are derived, but execution compares in C order), domains,
//! field selection and assignment (`(x).f`, `SET c.f = ...`), subscripts
//! of fixed-length types (`point`, `name`).

mod agg;
mod clause;
mod coerce;
pub(crate) mod collate;
pub(crate) mod cte;
mod expr;
pub(crate) mod setop;
mod sqljson;
mod sqljson_func;
mod sublink;
pub(crate) use expr::parse_type_string;
pub use expr::type_name_type_id_and_mod;
mod func;
mod identity;
mod jsontable;
mod xmltable;
pub(crate) use identity::assigned as identity_assigned;
mod merge;
mod modify;
pub(crate) use clause::sort_group_ops;
pub(crate) use modify::{
    foreign_wholerow, merge_matched, multiexpr_to_sublinks, returning_extras, whole_row,
    whole_row_junk,
};
mod onconflict;
mod relation;
pub(crate) mod target;

pub(crate) use agg::expand_grouping_sets;
pub(crate) use clause::ordering_op_properties;
pub use coerce::CoercionContext;
pub(crate) use coerce::is_polymorphic;

use crate::exec::typeio::{self, IoCx, oid::UNKNOWN};
use crate::nodes::*;
use catalog::{CatalogSnapshot, SearchPath};
use errors::{PgError, Result, error, sqlstate};
use parser::ast::{self, Stmt};
use storage::Oid;
use types::typoid;

pub(crate) const BTREE_AM_OID: Oid = 403;
pub(crate) const TYPCATEGORY_STRING: u8 = b'S';

/// What analysis reads: the catalogs, the session's search path, and the
/// query text (for error positions).
pub struct Cx<'a> {
    pub cat: &'a CatalogSnapshot,
    pub sp: &'a SearchPath,
    pub sql: &'a str,
    /// DateStyle, TimeZone etc. for evaluating literals.
    pub dt: &'a types::DateTimeConfig,
    /// Name resolution hooks (a SQL function's parameters, PL/pgSQL
    /// variables): `p_pre_columnref_hook` and friends.
    pub params: Option<&'a dyn ParamHooks>,
    /// WARNINGs raised while analyzing; [`Cx::take_warnings`] drains them.
    pub warnings: std::cell::RefCell<Vec<PgError>>,
    /// What analysis opened and made, for the passes after it.
    pub opened: Opened,
}

/// [`Cx::opened`].
#[derive(Default)]
pub struct Opened {
    /// The relations `parserOpenTable` resolved, with where they were
    /// named: their lock waits' errors point there.
    pub rels: std::cell::RefCell<Vec<(Oid, i32)>>,
    /// A SubLink was made (stock's `p_hasSubLinks`, for every level of
    /// the statement): false lets the walks for them skip the analyzed
    /// query.
    pub sublinks: std::cell::Cell<bool>,
}

impl<'a> Cx<'a> {
    /// The same context over another catalog snapshot (fresh warnings list).
    pub(crate) fn with_cat<'b>(&self, cat: &'b CatalogSnapshot) -> Cx<'b>
    where
        'a: 'b,
    {
        Cx {
            cat,
            sp: self.sp,
            sql: self.sql,
            dt: self.dt,
            params: self.params,
            warnings: Default::default(),
            opened: Default::default(),
        }
    }

    pub(crate) fn warn(&self, e: PgError) {
        self.warnings.borrow_mut().push(e);
    }

    pub(crate) fn take_warnings(&self) -> Vec<PgError> {
        self.warnings.take()
    }
}

/// `ParserSetupHook`'s callbacks (parse_node.h `p_pre_columnref_hook`,
/// `p_post_columnref_hook`, `p_paramref_hook`): resolve names and `$n`
/// that aren't table columns, typically to `PARAM_EXTERN` Params.
pub trait ParamHooks {
    /// Before normal column resolution; `Some` wins.
    fn pre_column_ref(&self, _cx: &Cx, _cref: &ast::ColumnRef) -> Result<Option<Expr>> {
        Ok(None)
    }
    /// After it, with what it found (`None`: no such column). `Some`
    /// replaces the result (the hook raises any ambiguity error itself).
    fn post_column_ref(
        &self,
        cx: &Cx,
        cref: &ast::ColumnRef,
        found: Option<&Expr>,
    ) -> Result<Option<Expr>>;
    /// `$n`; `None`: there is no such parameter.
    fn param_ref(&self, cx: &Cx, number: i32, location: i32) -> Result<Option<Expr>>;
    /// A reference to a field of a composite parameter (`p.f`, `fn.p.f`)
    /// nothing else matched: the parameter and the field name; the caller
    /// selects the field (`ParseFuncOrColumn` in the hook upstream).
    fn param_field(&self, _cx: &Cx, _cref: &ast::ColumnRef) -> Option<(Expr, String)> {
        None
    }
    /// `p_coerce_param_hook`: an `unknown` Param is being coerced to `target`.
    fn coerce_param(
        &self,
        _cx: &Cx,
        _param: &Param,
        _target: Oid,
        _typmod: i32,
        _location: i32,
    ) -> Result<Option<Expr>> {
        Ok(None)
    }
    /// `p_queryEnv`: a named transition table (`get_visible_ENR`), as its
    /// (column name, type, typmod) list.
    fn enr(&self, _name: &str) -> Option<Vec<(String, Oid, i32)>> {
        None
    }
}

/// The `$n` of PREPARE and Parse (parse_param.c `fixed_paramref_hook`,
/// `variable_paramref_hook`, `variable_coerce_param_hook`): `variable`
/// parameters past the declared ones are added with type `unknown` and
/// take the type of the first context they are coerced to.
#[derive(Debug, Default)]
pub struct ParseParams {
    pub types: std::cell::RefCell<Vec<Oid>>,
    pub variable: bool,
}

impl ParseParams {
    fn param(&self, cx: &Cx, n: usize, location: i32) -> Expr {
        let t = self.types.borrow()[n - 1];
        Expr::Param(Param {
            paramkind: ParamKind::Extern,
            paramid: n,
            paramtype: t,
            paramtypmod: -1,
            paramcollid: cx.cat.typ(t).map_or(0, |t| t.typcollation),
            location: Loc(location),
        })
    }

    /// `check_variable_parameters`: every `$n` has the type the parameter
    /// ended up with.
    pub fn check(&self, cx: &Cx, q: &Query) -> Result<()> {
        let types = self.types.borrow();
        let mut bad = None;
        walk_query(q, 0, &mut |e, _| {
            if let Expr::Param(p) = e
                && p.paramkind == ParamKind::Extern
                && types.get(p.paramid - 1) != Some(&p.paramtype)
            {
                bad.get_or_insert((p.paramid, p.location.0));
            }
            true
        });
        match bad {
            Some((n, loc)) => Err(cx.pos(
                error!(
                    sqlstate::INDETERMINATE_DATATYPE,
                    "could not determine data type of parameter $%d", n
                ),
                loc,
            )),
            None => Ok(()),
        }
    }
}

impl ParamHooks for ParseParams {
    fn post_column_ref(
        &self,
        _: &Cx,
        _: &ast::ColumnRef,
        _: Option<&Expr>,
    ) -> Result<Option<Expr>> {
        Ok(None)
    }

    fn param_ref(&self, cx: &Cx, number: i32, location: i32) -> Result<Option<Expr>> {
        if number < 1 {
            return Ok(None);
        }
        let n = number as usize;
        if n > self.types.borrow().len() {
            if !self.variable {
                return Ok(None);
            }
            self.types.borrow_mut().resize(n, UNKNOWN);
        }
        Ok(Some(self.param(cx, n, location)))
    }

    fn coerce_param(
        &self,
        cx: &Cx,
        param: &Param,
        target: Oid,
        typmod: i32,
        location: i32,
    ) -> Result<Option<Expr>> {
        if !self.variable || param.paramkind != ParamKind::Extern || param.paramtype != UNKNOWN {
            return Ok(None);
        }
        let n = param.paramid;
        let mut types = self.types.borrow_mut();
        let Some(pt) = types.get_mut(n - 1) else {
            return Err(cx.pos(
                error!(
                    sqlstate::UNDEFINED_PARAMETER,
                    "there is no parameter $%d", n
                ),
                param.location.0,
            ));
        };
        if *pt == UNKNOWN {
            *pt = target;
        } else if *pt != target {
            return Err(cx.pos(
                error!(
                    sqlstate::AMBIGUOUS_PARAMETER,
                    "inconsistent types deduced for parameter $%d", n
                )
                .detail(
                    "%s versus %s",
                    vec![cx.format_type(*pt).into(), cx.format_type(target).into()],
                ),
                param.location.0,
            ));
        }
        let mut p = param.clone();
        p.paramtype = target;
        p.paramtypmod = typmod;
        p.paramcollid = cx.cat.typ(target).map_or(0, |t| t.typcollation);
        if location >= 0 && (p.location.0 < 0 || location < p.location.0) {
            p.location = Loc(location);
        }
        Ok(Some(Expr::Param(p)))
    }
}

impl ParamHooks for FnParams {
    fn post_column_ref(
        &self,
        cx: &Cx,
        cref: &ast::ColumnRef,
        found: Option<&Expr>,
    ) -> Result<Option<Expr>> {
        Ok(match found {
            Some(_) => None,
            None => match self.column_ref(cx.cat, cref) {
                Some((p, None)) => Some(p),
                _ => None,
            },
        })
    }

    fn param_field(&self, cx: &Cx, cref: &ast::ColumnRef) -> Option<(Expr, String)> {
        match self.column_ref(cx.cat, cref)? {
            (p, Some(f)) => Some((p, f)),
            _ => None,
        }
    }

    fn param_ref(&self, cx: &Cx, number: i32, location: i32) -> Result<Option<Expr>> {
        Ok((number >= 1 && (number as usize) <= self.argtypes.len())
            .then(|| self.param(cx.cat, number as usize, location)))
    }
}

/// A SQL function's parameters as its body sees them (functions.c
/// `SQLFunctionParseInfo`, `sql_fn_parser_setup`).
#[derive(Clone, Debug, Default)]
pub struct FnParams {
    /// The function's name, which may qualify a parameter name.
    pub fname: String,
    /// Input argument types, polymorphic ones resolved.
    pub argtypes: Vec<Oid>,
    /// Input argument names (`None` for unnamed ones).
    pub argnames: Vec<Option<String>>,
    /// The call's input collation (0 = none).
    pub collation: Oid,
}

impl FnParams {
    /// `sql_fn_make_param`.
    pub fn param(&self, cat: &CatalogSnapshot, n: usize, location: i32) -> Expr {
        let t = self.argtypes[n - 1];
        let mut coll = cat.typ(t).map_or(0, |t| t.typcollation);
        if self.collation != 0 && coll != 0 {
            coll = self.collation;
        }
        Expr::Param(Param {
            paramkind: ParamKind::Extern,
            paramid: n,
            paramtype: t,
            paramtypmod: -1,
            paramcollid: coll,
            location: Loc(location),
        })
    }

    /// `sql_fn_resolve_param_name`.
    fn by_name(&self, cat: &CatalogSnapshot, name: &str, location: i32) -> Option<Expr> {
        let i = self
            .argnames
            .iter()
            .position(|n| n.as_deref() == Some(name))?;
        Some(self.param(cat, i + 1, location))
    }

    /// `sql_fn_post_column_ref` for a column reference nothing else
    /// matched: the parameter, and the field to select from it if any.
    // matches src/backend/executor/functions.c sql_fn_post_column_ref
    pub(crate) fn column_ref(
        &self,
        cat: &CatalogSnapshot,
        cref: &ast::ColumnRef,
    ) -> Option<(Expr, Option<String>)> {
        if cref.fields.len() > 3 {
            return None;
        }
        // A trailing `*` (whole-row reference) is left to the caller.
        let mut fields = cref.fields.as_slice();
        if let [rest @ .., ast::ColumnField::AStar] = fields {
            fields = rest;
        }
        let mut names = Vec::new();
        for f in fields {
            match f {
                ast::ColumnField::String(s) => names.push(s.as_str()),
                ast::ColumnField::AStar => return None,
            }
        }
        let loc = cref.location;
        match names.as_slice() {
            [a] => Some((self.by_name(cat, a, loc)?, None)),
            [f, b, c] if *f == self.fname => {
                Some((self.by_name(cat, b, loc)?, Some(c.to_string())))
            }
            [_, _, _] => None,
            [f, b]
                if *f == self.fname
                    && let Some(p) = self.by_name(cat, b, loc) =>
            {
                Some((p, None))
            }
            [a, b] => Some((self.by_name(cat, a, loc)?, Some(b.to_string()))),
            _ => None,
        }
    }
}

impl<'a> Cx<'a> {
    /// `parser_errposition`: point an error at byte offset `loc` (if known
    /// and the error has no position yet, like the errposition callback).
    pub fn pos(&self, e: PgError, loc: i32) -> PgError {
        // (a type name that failed to parse, read by regtypein: the callback's
        // position replaces the scanner's)
        let reparse = e
            .context
            .as_ref()
            .is_some_and(|c| c.id.starts_with("invalid type name"));
        // (no source text, as make_parsestate(NULL): parser_errposition gives 0)
        if loc >= 0 && !self.sql.is_empty() && (e.position.is_none() || reparse) {
            let p = parser::char_position(self.sql, loc as usize);
            e.position(p)
        } else {
            e
        }
    }

    pub fn io(&self) -> IoCx<'a> {
        IoCx {
            cat: self.cat,
            sp: self.sp,
            cfg: Default::default(),
            dt: self.dt,
            env: None,
        }
    }

    /// `format_type_be`.
    pub fn format_type(&self, t: Oid) -> String {
        format_type_be(self.cat, self.sp, t)
    }

    /// `get_type_category_preferred`.
    pub fn category(&self, t: Oid) -> (u8, bool) {
        self.cat
            .typ(t)
            .map_or((0, false), |t| (t.typcategory, t.typispreferred))
    }

    /// `get_array_type`.
    pub fn array_type(&self, t: Oid) -> Oid {
        self.cat.typ(t).map_or(0, |t| t.typarray)
    }

    /// `ISCOMPLEX`: a composite (row) type.
    pub fn is_complex(&self, t: Oid) -> bool {
        // typeOrDomainTypeRelid
        self.cat
            .typ(self.cat.base_type(t))
            .is_some_and(|t| t.typrelid != 0)
    }

    /// `type_is_rowtype` (domains over composites aside).
    pub fn type_is_rowtype(&self, t: Oid) -> bool {
        t == catalog::pseudo::RECORD || self.is_complex(t)
    }

    /// `type_is_array_domain`.
    pub fn is_array_domain(&self, t: Oid) -> bool {
        self.cat.element_type(self.cat.base_type(t)) != 0
    }

    /// `typeLen` / `typeByVal`.
    pub fn typlen(&self, t: Oid) -> i16 {
        self.cat.typ(t).map_or(-1, |t| t.typlen)
    }
}

/// `format_type_be` (format_type.c): SQL-standard names for the built-in
/// types, otherwise the name, schema-qualified if not visible.
pub fn format_type_be(cat: &CatalogSnapshot, sp: &SearchPath, typ: Oid) -> String {
    let Some(mut t) = cat.typ(typ) else {
        return "???".into();
    };
    let mut oid = typ;
    let mut is_array = false;
    if cat.element_type(typ) != 0 && t.typstorage != b'p' {
        oid = t.typelem;
        match cat.typ(oid) {
            Some(e) => t = e,
            None => return "???[]".into(),
        }
        is_array = true;
    }
    let special = match oid {
        1560 => Some("bit"),
        typoid::BOOL => Some("boolean"),
        typoid::BPCHAR => Some("character"),
        typoid::FLOAT4 => Some("real"),
        typoid::FLOAT8 => Some("double precision"),
        typoid::INT2 => Some("smallint"),
        typoid::INT4 => Some("integer"),
        typoid::INT8 => Some("bigint"),
        1700 => Some("numeric"),
        1186 => Some("interval"),
        1083 => Some("time without time zone"),
        1266 => Some("time with time zone"),
        1114 => Some("timestamp without time zone"),
        1184 => Some("timestamp with time zone"),
        1562 => Some("bit varying"),
        typoid::VARCHAR => Some("character varying"),
        114 => Some("json"),
        _ => None,
    };
    let mut buf = match special {
        Some(s) => s.to_string(),
        None => {
            let visible = cat.typename_get_typid(sp, &t.typname) == Some(oid);
            let q = |s: &str| guc::quote_identifier(s, false);
            match cat.namespace(t.typnamespace).filter(|_| !visible) {
                Some(n) => format!("{}.{}", q(&n.nspname), q(&t.typname)),
                None => q(&t.typname),
            }
        }
    };
    if is_array {
        buf.push_str("[]");
    }
    buf
}

/// `format_type_with_typemod`: the type with its modifier, e.g.
/// `character varying(3)`.
// ponytail: interval's fields and arrays of typmod'd types aren't spelled out.
pub fn format_type_with_typemod(cx: &Cx, t: Oid, typmod: i32) -> String {
    // A user-defined type's typmodout (possibly borrowed from a built-in one).
    if typmod >= 0 && t >= 16384 {
        let out = cx
            .cat
            .typ(t)
            .and_then(|ty| cx.cat.proc(ty.typmodout))
            .map_or("", |p| p.prosrc.as_str());
        let suffix = match out {
            "numerictypmodout" => {
                let m = typmod - 4;
                format!("({},{})", (m >> 16) & 0xffff, ((m & 0x7ff) ^ 1024) - 1024)
            }
            "varchartypmodout" | "bpchartypmodout" => format!("({})", typmod - 4),
            "bittypmodout" | "varbittypmodout" => format!("({typmod})"),
            _ => String::new(),
        };
        return cx.format_type(t) + &suffix;
    }
    match (t, typmod) {
        (typoid::BPCHAR, m) if m < 0 => "bpchar".into(),
        // and so is an array of it (the typmod applies to the element)
        (1014, m) if m < 0 => "bpchar[]".into(),
        // bit with typmod -1 is not BIT (= bit(1)): quoted so the parser keeps it
        (1560, m) if m < 0 => "\"bit\"".into(),
        (1561, m) if m < 0 => "\"bit\"[]".into(),
        (_, m) if m < 0 => cx.format_type(t),
        (typoid::BPCHAR | typoid::VARCHAR, m) => format!("{}({})", cx.format_type(t), m - 4),
        (1700, m) => {
            let m = m - 4;
            format!(
                "numeric({},{})",
                (m >> 16) & 0xffff,
                ((m & 0x7ff) ^ 1024) - 1024
            )
        }
        // bittypmodout: (n)
        (1560, m) => format!("bit({m})"),
        (1562, m) => format!("bit varying({m})"),
        // timestamptypmodout / timetypmodout: the precision goes before
        // the "with(out) time zone"
        (1083, m) => format!("time({m}) without time zone"),
        (1266, m) => format!("time({m}) with time zone"),
        (1114, m) => format!("timestamp({m}) without time zone"),
        (1184, m) => format!("timestamp({m}) with time zone"),
        _ => cx.format_type(t),
    }
}

/// One FROM item as name lookup sees it (`ParseNamespaceItem`).
#[derive(Clone, Debug)]
pub(crate) struct NsItem {
    pub rtindex: usize,
    /// Its name and column names (`p_names`).
    pub names: std::rc::Rc<Alias>,
    /// What each column is (`p_nscolumns`); `None` for a dropped column.
    pub columns: std::rc::Rc<Vec<Option<Expr>>>,
    pub rel_visible: bool,
    pub cols_visible: bool,
    /// Visible only to LATERAL items (`p_lateral_only`), and if so whether
    /// a reference is allowed (`p_lateral_ok`).
    pub lateral_only: bool,
    pub lateral_ok: bool,
    /// OLD or NEW in RETURNING (`p_returning_type`).
    pub returning: ReturningType,
    /// Trailing columns `*` doesn't expand (a WITH item's SEARCH/CYCLE
    /// columns: `n_dontexpand_columns`).
    pub dontexpand: usize,
}

/// Where an expression is (`ParseExprKind`): what aggregates (and column
/// references, in a DEFAULT) may appear there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExprKind {
    Other,
    SelectTarget,
    Where,
    /// COPY FROM's WHERE.
    CopyWhere,
    JoinOn,
    Having,
    Filter,
    GroupBy,
    OrderBy,
    Limit,
    Offset,
    Values,
    /// A single-row VALUES (INSERT's), which is like a target list.
    ValuesSingle,
    FromFunction,
    FromSubselect,
    DistinctOn,
    UpdateSource,
    Returning,
    MergeWhen,
    MergeReturning,
    ColumnDefault,
    /// ALTER COLUMN TYPE ... USING.
    AlterColTransform,
    WindowPartition,
    WindowOrder,
    WindowFrameRange,
    WindowFrameRows,
    WindowFrameGroups,
    /// CYCLE ... TO/DEFAULT values.
    CycleMark,
    IndexExpression,
    IndexPredicate,
    StatsExpression,
    CheckConstraint,
    TriggerWhen,
    Policy,
    PartitionBound,
    PartitionExpression,
    GeneratedColumn,
}

impl ExprKind {
    /// `ParseExprKindName`.
    pub fn name(self) -> &'static str {
        match self {
            ExprKind::Other => "unrecognized",
            ExprKind::SelectTarget => "SELECT",
            ExprKind::Where => "WHERE",
            ExprKind::CopyWhere => "COPY FROM WHERE conditions",
            ExprKind::JoinOn => "JOIN/ON",
            ExprKind::Having => "HAVING",
            ExprKind::Filter => "FILTER",
            ExprKind::GroupBy => "GROUP BY",
            ExprKind::OrderBy => "ORDER BY",
            ExprKind::Limit => "LIMIT",
            ExprKind::Offset => "OFFSET",
            ExprKind::Values | ExprKind::ValuesSingle => "VALUES",
            ExprKind::FromFunction => "functions in FROM",
            ExprKind::FromSubselect => "sub-SELECT in FROM",
            ExprKind::DistinctOn => "DISTINCT ON",
            ExprKind::UpdateSource => "UPDATE",
            ExprKind::Returning | ExprKind::MergeReturning => "RETURNING",
            ExprKind::MergeWhen => "MERGE WHEN",
            ExprKind::ColumnDefault => "DEFAULT",
            ExprKind::IndexExpression => "index expression",
            ExprKind::IndexPredicate => "index predicate",
            ExprKind::StatsExpression => "statistics expression",
            ExprKind::CheckConstraint => "CHECK",
            ExprKind::TriggerWhen => "WHEN",
            ExprKind::Policy => "POLICY",
            ExprKind::PartitionBound => "partition bound",
            ExprKind::PartitionExpression => "PARTITION BY",
            ExprKind::GeneratedColumn => "GENERATED AS",
            ExprKind::AlterColTransform => "transform expression",
            ExprKind::CycleMark => "CYCLE",
            ExprKind::WindowPartition => "window PARTITION BY",
            ExprKind::WindowOrder => "window ORDER BY",
            ExprKind::WindowFrameRange => "window RANGE",
            ExprKind::WindowFrameRows => "window ROWS",
            ExprKind::WindowFrameGroups => "window GROUPS",
        }
    }
}

/// Per-query analysis state (`ParseState`). `parent` is the query this
/// one is nested in (sublinks, FROM subqueries, WITH items, set operation
/// leaves): its names are visible here as outer references.
pub(crate) struct ParseState<'a> {
    pub cx: &'a Cx<'a>,
    pub parent: Option<&'a ParseState<'a>>,
    pub rtable: Vec<RangeTblEntry>,
    pub joinlist: Vec<JoinNode>,
    pub namespace: Vec<NsItem>,
    /// What is being analyzed (`p_expr_kind`).
    pub expr_kind: ExprKind,
    /// An aggregate call of this level was seen (`p_hasAggs`; set from
    /// nested queries for outer-level aggregates).
    pub has_aggs: std::cell::Cell<bool>,
    /// Set-returning calls seen so far and where the last one is
    /// (`p_last_srf`: a change in the count means one was seen).
    pub srf_count: usize,
    pub last_srf: i32,
    /// A LATERAL item is being analyzed: `lateral_only` items are visible.
    pub lateral_active: bool,
    /// Range table entries that are LATERAL (`rte->lateral`), for the deparser.
    pub lateral: Vec<usize>,
    /// WITH items in scope (`p_ctenamespace`) and those not yet in scope
    /// (`p_future_ctes`, for error hints).
    pub ctes: Vec<std::rc::Rc<cte::CteItem>>,
    pub future_ctes: Vec<String>,
    /// The WITH item whose query this is (`p_parent_cte`).
    pub parent_cte: Option<std::rc::Rc<cte::CteItem>>,
    /// Unknown-type outputs become text (`p_resolve_unknowns`).
    pub resolve_unknowns: bool,
    /// The WINDOW clause, then each new OVER specification
    /// (`p_windowdefs`; a window function's `winref` is 1 + its index).
    pub windowdefs: Vec<ast::WindowDef>,
    /// A window function call of this level was seen (`p_hasWindowFuncs`).
    pub has_window_funcs: bool,
    /// A rule action (`transformRuleStmt`): INSERT/UPDATE/DELETE keep the
    /// target list as written, without what the rewriter adds
    /// (`rewriteTargetListIU`: defaults, unchanged columns, row identity).
    pub rule_action: bool,
    /// A MERGE INSERT action's single-row DEFAULT stays a marker until the
    /// rewriter (rewrite.rs `values_defaults`), so the stored query deparses it.
    pub keep_default_marker: bool,
    /// The UPDATE/DELETE/MERGE target's range table index
    /// (`p_target_nsitem`), for check_lateral_ref_ok's hint.
    pub target_rti: Option<usize>,
    /// Per range table index, the outer joins finished so far that null
    /// its columns (`p_nullingrels`, see [`crate::nodes::nullingrels`]).
    pub nullingrels: Vec<std::collections::BTreeSet<usize>>,
}

impl ParseState<'_> {
    /// `markNullableIfNeeded` for the Vars of this level in `e` (a
    /// namespace column's expression, before any level adjustment).
    pub fn mark_nullable(&self, e: &mut Expr) {
        crate::nodes::read::map_exprs(e, 0, &mut |e, d| {
            if let Expr::Var(v) = e
                && v.varlevelsup == d
                && let Some(n) = self.nullingrels.get(v.varno)
            {
                v.varnullingrels.extend(n);
            }
            true
        });
    }

    /// `markRelsAsNulledBy`: the relations and joins under `n` are nulled
    /// by join `jindex`.
    pub fn mark_rels_as_nulled_by(&mut self, n: &JoinNode, jindex: usize) {
        let varno = match n {
            JoinNode::Rel(r) => *r,
            JoinNode::Join(j) => {
                self.mark_rels_as_nulled_by(&j.larg, jindex);
                self.mark_rels_as_nulled_by(&j.rarg, jindex);
                j.rtindex
            }
        };
        if self.nullingrels.len() <= varno {
            self.nullingrels.resize(varno + 1, Default::default());
        }
        self.nullingrels[varno].insert(jindex);
    }

    /// The error when a set-returning call seen since `before` sits inside
    /// a construct that can't run sets (CASE, COALESCE, ...).
    pub fn check_no_srf(&self, before: usize, what: &str) -> Result<()> {
        if self.srf_count == before {
            return Ok(());
        }
        Err(self.pos(
            error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in %s", what
            )
            .hint(
                "You might be able to move the set-returning function into a LATERAL FROM item.",
                vec![],
            ),
            self.last_srf,
        ))
    }

    /// `check_srf_call_placement`: a set-returning call at `location`,
    /// with `before` the count before its arguments were analyzed.
    pub fn check_srf_call_placement(&self, before: usize, location: i32) -> Result<()> {
        let err = match self.expr_kind {
            ExprKind::Other
            | ExprKind::SelectTarget
            | ExprKind::GroupBy
            | ExprKind::OrderBy
            | ExprKind::ValuesSingle => return Ok(()),
            ExprKind::FromFunction if self.srf_count == before => return Ok(()),
            ExprKind::FromFunction => {
                return Err(self.pos(
                    error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "set-returning functions must appear at top level of FROM"
                    ),
                    self.last_srf,
                ));
            }
            ExprKind::JoinOn => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in JOIN conditions"
            ),
            ExprKind::ColumnDefault => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in DEFAULT expressions"
            ),
            ExprKind::IndexExpression => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in index expressions"
            ),
            ExprKind::StatsExpression => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in statistics expressions"
            ),
            ExprKind::PartitionBound => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in partition bound"
            ),
            ExprKind::PartitionExpression => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in partition key expressions"
            ),
            ExprKind::IndexPredicate => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in index predicates"
            ),
            ExprKind::GeneratedColumn => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in column generation expressions"
            ),
            ExprKind::CheckConstraint => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in check constraints"
            ),
            ExprKind::TriggerWhen => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in trigger WHEN conditions"
            ),
            ExprKind::Policy => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in policy expressions"
            ),
            ExprKind::MergeWhen => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in MERGE WHEN conditions"
            ),
            ExprKind::AlterColTransform => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in transform expressions"
            ),
            ExprKind::WindowPartition
            | ExprKind::WindowOrder
            | ExprKind::WindowFrameRange
            | ExprKind::WindowFrameRows
            | ExprKind::WindowFrameGroups => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in window definitions"
            ),
            k => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "set-returning functions are not allowed in %s",
                k.name()
            ),
        };
        Err(self.pos(err, location))
    }
}

pub(crate) fn not_supported(what: &'static str) -> PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "%s is not supported yet", what
    )
}

impl<'a> ParseState<'a> {
    pub fn new(cx: &'a Cx<'a>) -> ParseState<'a> {
        ParseState {
            cx,
            parent: None,
            rtable: Vec::new(),
            joinlist: Vec::new(),
            namespace: Vec::new(),
            expr_kind: ExprKind::Other,
            has_aggs: Default::default(),
            srf_count: 0,
            last_srf: -1,
            lateral_active: false,
            lateral: Vec::new(),
            ctes: Vec::new(),
            future_ctes: Vec::new(),
            parent_cte: None,
            resolve_unknowns: true,
            windowdefs: Vec::new(),
            has_window_funcs: false,
            rule_action: false,
            keep_default_marker: false,
            target_rti: None,
            nullingrels: Vec::new(),
        }
    }

    /// `make_parsestate(parent)`.
    pub fn child(parent: &'a ParseState<'a>) -> ParseState<'a> {
        ParseState {
            parent: Some(parent),
            ..ParseState::new(parent.cx)
        }
    }

    /// The query `levels` up.
    pub fn up(&self, levels: u32) -> &ParseState<'a> {
        let mut p = self;
        for _ in 0..levels {
            p = p.parent.expect("query level");
        }
        p
    }

    pub fn pos(&self, e: PgError, loc: i32) -> PgError {
        self.cx.pos(e, loc)
    }

    /// Run `f` with `p_expr_kind` set to `k`.
    pub fn with_kind<T>(
        &mut self,
        k: ExprKind,
        f: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let saved = std::mem::replace(&mut self.expr_kind, k);
        let r = f(self);
        self.expr_kind = saved;
        r
    }
}

/// `transformStmt`: analyze one statement. Only SELECT, VALUES and INSERT.
pub fn analyze(cx: &Cx, stmt: &Stmt) -> Result<Query> {
    analyze_in(ParseState::new(cx), stmt)
}

/// `parse_analyze` of a statement to run: [`analyze`], with the
/// permissions each relation entry needs recorded on it (stock's analyzer
/// does that as it builds them: `addRTEPermissionInfo`) and the functions
/// called collected into `funcs`, in the same walk ([`crate::aclchk::mark_with_funcs`]).
pub(crate) fn analyze_stmt(
    cx: &Cx,
    stmt: &Stmt,
    funcs: &mut crate::aclchk::Perms,
) -> Result<Query> {
    let mut q = analyze(cx, stmt)?;
    crate::aclchk::mark_with_funcs(cx.cat, &mut q, Some(stmt), funcs);
    Ok(q)
}

/// [`analyze`] in a parse state set up by the caller (a rule action's,
/// holding OLD and NEW).
pub(crate) fn analyze_in(ps: ParseState, stmt: &Stmt) -> Result<Query> {
    errors::check_stack_depth()?;
    let cx = ps.cx;
    match stmt {
        Stmt::Select(s) => transform_select(ps, s),
        Stmt::Insert(i) => transform_insert_stmt(ps, i),
        Stmt::Update(u) => modify::transform_update_stmt(ps, u),
        Stmt::Delete(d) => modify::transform_delete_stmt(ps, d),
        Stmt::Merge(m) => merge::transform_merge_stmt(ps, m),
        Stmt::Return(r) => transform_return_stmt(ParseState::new(cx), r),
        Stmt::PLAssign(a) => transform_pl_assign_stmt(ParseState::new(cx), a),
        // transformStmt's default: CMD_UTILITY (only NOTIFY gets here, as a rule action)
        Stmt::Notify(n) => {
            let mut q = empty_query(CmdType::Select);
            q.utility = Some(n.clone());
            Ok(q)
        }
        _ => Err(not_supported("this statement")),
    }
}

/// `transformReturnStmt`: `RETURN expr` of a SQL-standard function body,
/// a SELECT of one unnamed column.
fn transform_return_stmt(mut ps: ParseState, r: &ast::ReturnStmt) -> Result<Query> {
    let cx = ps.cx;
    let mut q = empty_query(CmdType::Select);
    q.is_return = true;
    let expr = ps.with_kind(ExprKind::SelectTarget, |ps| ps.transform_expr(&r.returnval))?;
    q.target_list = vec![TargetEntry {
        expr,
        resno: 1,
        resname: None,
        ressortgroupref: 0,
        resorigtbl: 0,
        resorigcol: 0,
        resjunk: false,
    }];
    if ps.resolve_unknowns {
        ps.resolve_target_list_unknowns(&mut q.target_list)?;
    }
    q.has_aggs = ps.has_aggs.get();
    q.has_window_funcs = ps.has_window_funcs;
    q.lateral = ps.lateral;
    q.rtable = ps.rtable;
    q.jointree = FromExpr {
        fromlist: ps.joinlist,
        quals: None,
    };
    collate::try_assign_query_collations(cx, &mut q)?;
    if q.has_aggs {
        agg::parse_check_aggregates(cx, &mut q)?;
    }
    Ok(q)
}

pub(crate) fn empty_query(command_type: CmdType) -> Query {
    Query {
        command_type,
        override_: ast::OverridingKind::NotSet,
        rtable: Vec::new(),
        jointree: FromExpr::default(),
        target_list: Vec::new(),
        sort_clause: Vec::new(),
        group_clause: Vec::new(),
        grouping_sets: Vec::new(),
        group_distinct: false,
        having_qual: None,
        has_aggs: false,
        limit_offset: None,
        limit_count: None,
        limit_with_ties: false,
        result_relation: 0,
        returning_list: Vec::new(),
        returning_old_alias: None,
        returning_new_alias: None,
        distinct_clause: Vec::new(),
        has_distinct_on: false,
        is_return: false,
        set_operations: None,
        cte_list: Vec::new(),
        has_window_funcs: false,
        window_clause: Vec::new(),
        on_conflict: None,
        merge_action_list: Vec::new(),
        merge_join_condition: None,
        merge_target_relation: 0,
        lateral: Vec::new(),
        constraint_deps: Vec::new(),
        with_check_options: Vec::new(),
        has_row_security: false,
        result_check_as: 0,
        result_select: None,
        rls_perms: Vec::new(),
        locked: Vec::new(),
        pushed_lock: None,
        row_locking: false,
        row_marks: Vec::new(),
        placeholders: Vec::new(),
        nulled_lateral: Vec::new(),
        utility: None,
    }
}

/// `parse_sub_analyze`: a SELECT nested in `parent`'s query.
pub(crate) fn parse_sub_analyze(
    parent: &ParseState,
    s: &ast::SelectStmt,
    parent_cte: Option<std::rc::Rc<cte::CteItem>>,
    resolve_unknowns: bool,
) -> Result<Query> {
    let mut ps = ParseState::child(parent);
    ps.parent_cte = parent_cte;
    ps.resolve_unknowns = resolve_unknowns;
    transform_select(ps, s)
}

/// `transformStmt` for a SelectStmt, by shape: set operation, VALUES or
/// plain SELECT.
pub(crate) fn transform_select(ps: ParseState, s: &ast::SelectStmt) -> Result<Query> {
    errors::check_stack_depth()?;
    if s.op != ast::SetOperation::None {
        return setop::transform_set_operation_stmt(ps, s);
    }
    if !s.values_lists.is_empty() {
        return transform_values_clause(ps, s);
    }
    transform_select_stmt(ps, s, None)
}

/// `transformPLAssignStmt`'s passthrough: the target and the indirection
/// still to apply.
struct Assign<'s> {
    stmt: &'s ast::PLAssignStmt,
    target: Expr,
    indirection: &'s [ast::IndirectionEl],
}

/// `transformPLAssignStmt`: the value as a one-column SELECT, coerced to
/// the target variable's type (or assigned into its element).
fn transform_pl_assign_stmt(mut ps: ParseState, a: &ast::PLAssignStmt) -> Result<Query> {
    let mut fields = vec![ast::ColumnField::String(a.name.clone())];
    let mut ind = &a.indirection[..];
    let mut n = a.nnames;
    while n > 1 {
        match ind.first() {
            Some(ast::IndirectionEl::String(s)) => fields.push(ast::ColumnField::String(s.clone())),
            Some(_) => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "invalid name count in PLAssignStmt"
                ));
            }
            None => break,
        }
        ind = &ind[1..];
        n -= 1;
    }
    let cref = ast::ColumnRef {
        fields,
        location: a.location,
    };
    let target = ps.transform_expr(&ast::Node::ColumnRef(cref))?;
    ps.resolve_unknowns = false;
    transform_select_stmt(
        ps,
        &a.val,
        Some(Assign {
            stmt: a,
            target,
            indirection: ind,
        }),
    )
}

/// `transformPLAssignStmtTarget`.
fn pl_assign_target(ps: &mut ParseState, tl: &mut [TargetEntry], a: Assign) -> Result<()> {
    if tl.len() != 1 {
        let n = tl.len() as i32;
        return Err(if n == 1 {
            error!(
                sqlstate::SYNTAX_ERROR,
                "assignment source returned %d column", n
            )
        } else {
            error!(
                sqlstate::SYNTAX_ERROR,
                "assignment source returned %d columns", n
            )
        });
    }
    let (ttype, ttypmod) = (a.target.typ(), a.target.typmod());
    let e = std::mem::replace(&mut tl[0].expr, null_const(UNKNOWN));
    let t = e.typ();
    let loc = e.location();
    tl[0].expr = if !a.indirection.is_empty() {
        let att = catalog::PgAttribute {
            attrelid: 0,
            attname: a.stmt.name.clone(),
            atttypid: ttype,
            attlen: -1,
            attnum: 0,
            atttypmod: ttypmod,
            attndims: 0,
            attbyval: false,
            attalign: b'i',
            attstorage: b'x',
            attcompression: 0,
            attnotnull: false,
            atthasdef: false,
            atthasmissing: false,
            attidentity: 0,
            attgenerated: 0,
            attisdropped: false,
            attislocal: true,
            attinhcount: 0,
            attcollation: a.target.collation(),
            attoptions: None,
            attmissingval: None,
            attstattarget: None,
            attfdwoptions: None,
        };
        let tloc = a.target.location();
        ps.transform_assigned_target(e, &a.stmt.name, &att, a.indirection, a.target, tloc)?
    } else if ttype != t && ps.cx.type_is_rowtype(ttype) && ps.cx.type_is_rowtype(t) {
        e
    } else {
        match ps.cx.coerce_to_target_type(
            e,
            t,
            ttype,
            ttypmod,
            CoercionContext::Plpgsql,
            ast::CoercionForm::ImplicitCast,
            -1,
        )? {
            Some(e) => e,
            None => {
                return Err(ps.pos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "variable \"%s\" is of type %s but expression is of type %s",
                        &a.stmt.name,
                        ps.cx.format_type(ttype),
                        ps.cx.format_type(t)
                    )
                    .hint("You will need to rewrite or cast the expression.", vec![]),
                    loc,
                ));
            }
        }
    };
    Ok(())
}

/// `transformSelectStmt`.
fn transform_select_stmt(
    mut ps: ParseState,
    s: &ast::SelectStmt,
    assign: Option<Assign>,
) -> Result<Query> {
    errors::check_stack_depth()?;
    let cx = ps.cx;
    let mut q = empty_query(CmdType::Select);
    if let Some(w) = &s.with_clause {
        ps.transform_with_clause(w)?;
    }
    // matches src/backend/parser/analyze.c transformSelectStmt: the allowed
    // INTO was stripped by the caller (transformOptionalSelectInto).
    if let Some(i) = &s.into_clause {
        let e = error!(
            sqlstate::SYNTAX_ERROR,
            "SELECT ... INTO is not allowed here"
        );
        return Err(cx.pos(e, i.rel.location));
    }
    ps.transform_from_clause(&s.from_clause)?;
    ps.windowdefs = s.window_clause.clone();
    q.target_list = ps.with_kind(ExprKind::SelectTarget, |ps| {
        ps.transform_target_list(&s.target_list)
    })?;
    ps.mark_target_list_origins(&mut q.target_list);
    if let Some(a) = assign {
        pl_assign_target(&mut ps, &mut q.target_list, a)?;
    }
    let quals = ps.transform_where_clause(s.where_clause.as_ref(), "WHERE")?;
    q.having_qual = ps.transform_where_clause(s.having_clause.as_ref(), "HAVING")?;
    q.sort_clause = ps.transform_sort_clause(&s.sort_clause, &mut q.target_list, false)?;
    (q.group_clause, q.grouping_sets) =
        ps.transform_group_clause(&s.group_clause, &mut q.target_list, &q.sort_clause)?;
    q.group_distinct = s.group_distinct;
    match &s.distinct_clause {
        None => {}
        Some(d) if d.is_empty() => {
            q.distinct_clause = ps.transform_distinct_clause(&mut q.target_list, &q.sort_clause)?;
        }
        Some(d) => {
            q.distinct_clause =
                ps.transform_distinct_on_clause(d, &mut q.target_list, &q.sort_clause)?;
            q.has_distinct_on = true;
        }
    }
    ps.transform_limits(s, &mut q)?;
    q.window_clause = ps.transform_window_definitions(&mut q.target_list)?;
    if ps.resolve_unknowns {
        ps.resolve_target_list_unknowns(&mut q.target_list)?;
    }
    q.has_aggs = ps.has_aggs.get();
    q.has_window_funcs = ps.has_window_funcs;
    q.cte_list = ps.take_cte_list();
    q.lateral = ps.lateral;
    q.rtable = ps.rtable;
    q.jointree = FromExpr {
        fromlist: ps.joinlist,
        quals,
    };
    collate::try_assign_query_collations(cx, &mut q)?;
    if q.has_aggs
        || !q.group_clause.is_empty()
        || q.having_qual.is_some()
        || !q.grouping_sets.is_empty()
    {
        agg::parse_check_aggregates(cx, &mut q)?;
    }
    if let Some(l) = s.locking_clause.first() {
        check_select_locking(&q, l.strength)?;
    }
    // transformLockingClause: FOR UPDATE OF names relations of the FROM clause
    // (not a rule's OLD and NEW); the subqueries it reaches lock their
    // relations too (pushedDown)
    let mut pushed = Vec::new();
    for l in &s.locking_clause {
        fn in_from(n: &JoinNode, out: &mut Vec<usize>) {
            match n {
                JoinNode::Rel(r) => out.push(*r),
                JoinNode::Join(j) => {
                    out.push(j.rtindex);
                    in_from(&j.larg, out);
                    in_from(&j.rarg, out);
                }
            }
        }
        let mut visible = Vec::new();
        q.jointree
            .fromlist
            .iter()
            .for_each(|n| in_from(n, &mut visible));
        // A join's USING alias is visible as a relation name.
        fn using_alias(n: &JoinNode, rti: usize) -> Option<&str> {
            match n {
                JoinNode::Rel(_) => None,
                JoinNode::Join(j) if j.rtindex == rti => {
                    j.info.using_alias.as_ref().map(|a| a.aliasname.as_str())
                }
                JoinNode::Join(j) => using_alias(&j.larg, rti).or(using_alias(&j.rarg, rti)),
            }
        }
        for rv in &l.locked_rels {
            let found = visible.iter().copied().find(|&i| {
                let rte = &q.rtable[i - 1];
                let name = match (&rte.alias, &rte.kind) {
                    (None, RteKind::Join { .. }) => {
                        q.jointree.fromlist.iter().find_map(|n| using_alias(n, i))
                    }
                    (None, RteKind::Subquery(_) | RteKind::Values { .. }) => None,
                    _ => Some(rte.eref.aliasname.as_str()),
                };
                name == Some(rv.relname.as_str())
            });
            if let Some(i) = found
                && let RteKind::Subquery(sq) = &q.rtable[i - 1].kind
            {
                lock_subquery(sq, l.strength, false)?;
                pushed.push((i, l.strength, l.wait_policy));
            }
            if let Some(i) = found
                && matches!(q.rtable[i - 1].kind, RteKind::Join { .. })
            {
                return Err(cx.pos(
                    PgError::new(
                        errors::Severity::Error,
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "%s cannot be applied to a join",
                        errors::args![setop::lcs_as_string(l.strength)],
                    ),
                    rv.location,
                ));
            }
            if found.is_none() {
                return Err(cx.pos(
                    PgError::new(
                        errors::Severity::Error,
                        sqlstate::UNDEFINED_TABLE,
                        "relation \"%s\" in %s clause not found in FROM clause",
                        errors::args![rv.relname.as_str(), setop::lcs_as_string(l.strength)],
                    ),
                    rv.location,
                ));
            }
        }
    }
    // FOR UPDATE with no OF list reaches the subqueries of FROM too
    for l in s.locking_clause.iter().filter(|l| l.locked_rels.is_empty()) {
        for r in from_rtindexes(&q) {
            if let RteKind::Subquery(sq) = &q.rtable[r - 1].kind {
                lock_subquery(sq, l.strength, false)?;
                pushed.push((r, l.strength, l.wait_policy));
            }
        }
    }
    for (r, strength, wait) in pushed {
        if let RteKind::Subquery(sq) = &mut q.rtable[r - 1].kind {
            push_row_marks(sq, strength, wait);
        }
    }
    // the row marks of a subquery too (a top-level SELECT's are set again
    // with its locked views, aclchk::mark)
    q.row_marks = crate::rowsecurity::row_marks(&q, &s.locking_clause);
    Ok(q)
}

/// `CheckSelectLocking`: what FOR [KEY] UPDATE/SHARE cannot go with.
// matches src/backend/parser/analyze.c CheckSelectLocking
pub(crate) fn check_select_locking(q: &Query, strength: ast::LockClauseStrength) -> Result<()> {
    let what = setop::lcs_as_string(strength);
    let not = |id| {
        Err(PgError::new(
            errors::Severity::Error,
            sqlstate::FEATURE_NOT_SUPPORTED,
            id,
            errors::args![what],
        ))
    };
    if q.set_operations.is_some() {
        return not("%s is not allowed with UNION/INTERSECT/EXCEPT");
    }
    if !q.distinct_clause.is_empty() {
        return not("%s is not allowed with DISTINCT clause");
    }
    if !q.group_clause.is_empty() || !q.grouping_sets.is_empty() {
        return not("%s is not allowed with GROUP BY clause");
    }
    if q.having_qual.is_some() {
        return not("%s is not allowed with HAVING clause");
    }
    if q.has_aggs {
        return not("%s is not allowed with aggregate functions");
    }
    if q.has_window_funcs {
        return not("%s is not allowed with window functions");
    }
    fn srf(e: &Expr) -> bool {
        matches!(e, Expr::Func(f) if f.funcretset) || e.children().into_iter().any(srf)
    }
    if q.target_list.iter().any(|t| srf(&t.expr)) {
        return not("%s is not allowed with set-returning functions in the target list");
    }
    Ok(())
}

/// The range table indexes of `q`'s FROM clause (relations and subqueries
/// that are not a rule's OLD and NEW).
pub(crate) fn from_rtindexes(q: &Query) -> Vec<usize> {
    fn go(n: &JoinNode, out: &mut Vec<usize>) {
        match n {
            JoinNode::Rel(r) => out.push(*r),
            JoinNode::Join(j) => {
                go(&j.larg, out);
                go(&j.rarg, out);
            }
        }
    }
    let mut out = Vec::new();
    q.jointree.fromlist.iter().for_each(|n| go(n, &mut out));
    out
}

/// `transformLockingClause(pstate, subquery, allrels, pushedDown = true)`:
/// a FOR UPDATE reaching subquery `sq` marks every relation of its FROM
/// (and of its subqueries'); `applyLockingClause` merges a mark already
/// there.
pub(crate) fn push_row_marks(
    sq: &mut Query,
    strength: ast::LockClauseStrength,
    wait: ast::LockWaitPolicy,
) {
    use ast::LockWaitPolicy as W;
    let rank = |w: W| match w {
        W::Block => 0,
        W::Skip => 1,
        W::Error => 2,
    };
    for r in from_rtindexes(sq) {
        match &mut sq.rtable[r - 1].kind {
            RteKind::Relation { .. } => match sq.row_marks.iter_mut().find(|m| m.rti == r) {
                Some(m) => {
                    m.strength = m.strength.max(strength);
                    if rank(wait) > rank(m.wait) {
                        m.wait = wait;
                    }
                }
                None => sq.row_marks.push(crate::nodes::RowMark {
                    rti: r,
                    strength,
                    wait,
                    pushed: true,
                }),
            },
            RteKind::Subquery(s2) => push_row_marks(s2, strength, wait),
            _ => {}
        }
    }
}

/// The locking pushed down into a subquery: `transformLockingClause` on it
/// with the all-relations clause. For a view (`rewritten`) it is
/// `markQueryForLocking`, and only a query with a relation or subquery in
/// its FROM ends up with a row mark for the planner to check
/// (`preprocess_rowmarks`); a set operation's leaves are not in its FROM.
pub(crate) fn lock_subquery(
    sq: &Query,
    strength: ast::LockClauseStrength,
    rewritten: bool,
) -> Result<()> {
    let from = from_rtindexes(sq);
    let marked = from.iter().any(|&r| {
        matches!(
            sq.rtable[r - 1].kind,
            RteKind::Relation { .. } | RteKind::Subquery(_)
        )
    });
    if marked || !rewritten {
        check_select_locking(sq, strength)?;
    }
    for r in from {
        if let RteKind::Subquery(s2) = &sq.rtable[r - 1].kind {
            lock_subquery(s2, strength, rewritten)?;
        }
    }
    Ok(())
}

///`transformValuesClause`: a bare `VALUES (...), (...)`.
fn transform_values_clause(mut ps: ParseState, s: &ast::SelectStmt) -> Result<Query> {
    let cx = ps.cx;
    let mut q = empty_query(CmdType::Select);
    if let Some(w) = &s.with_clause {
        ps.transform_with_clause(w)?;
    }
    let mut lists: Vec<Vec<Expr>> = Vec::new();
    for sub in &s.values_lists {
        let l = ps.with_kind(ExprKind::Values, |ps| ps.transform_expression_list(sub))?;
        if let Some(first) = lists.first()
            && first.len() != l.len()
        {
            return Err(ps.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "VALUES lists must all be the same length"
                ),
                parser::ast::Node::List(sub.clone()).location(),
            ));
        }
        lists.push(l);
    }
    let ncols = lists[0].len();
    let (mut coltypes, mut coltypmods) = (Vec::new(), Vec::new());
    for i in 0..ncols {
        let col: Vec<&Expr> = lists.iter().map(|l| &l[i]).collect();
        let t = ps.cx.select_common_type(&col, Some("VALUES"))?;
        let mut typmod = None;
        for l in lists.iter_mut() {
            let e = std::mem::replace(&mut l[i], null_const(UNKNOWN));
            l[i] = ps.cx.coerce_to_common_type(e, t, "VALUES")?;
            // The common typmod, if all agree (as in transformValuesClause).
            let m = l[i].typmod();
            typmod = match typmod {
                None => Some(m),
                Some(p) if p == m => Some(p),
                _ => Some(-1),
            };
        }
        coltypes.push(t);
        coltypmods.push(typmod.unwrap_or(-1));
    }
    let colcolls = values_collations(cx, &mut lists);
    let colnames: Vec<String> = (1..=ncols).map(|i| format!("column{i}")).collect();
    let rti = ps.add_rte(RangeTblEntry {
        kind: RteKind::Values {
            lists,
            coltypes: coltypes.clone(),
            coltypmods: coltypmods.clone(),
        },
        alias: None,
        eref: Alias {
            aliasname: "*VALUES*".into(),
            colnames: colnames.clone().into(),
        },
        security_barrier: false,
        security_quals: Vec::new(),
        perm: None,
        tablesample: None,
    });
    let columns: Vec<Option<Expr>> = (0..ncols)
        .map(|i| {
            Some(var(
                rti,
                i as i16 + 1,
                coltypes[i],
                coltypmods[i],
                colcolls[i],
            ))
        })
        .collect();
    ps.joinlist.push(JoinNode::Rel(rti));
    ps.namespace.push(NsItem {
        rtindex: rti,
        names: Alias {
            aliasname: "*VALUES*".into(),
            colnames: colnames.clone().into(),
        }
        .into(),
        columns: columns.clone().into(),
        rel_visible: false,
        cols_visible: true,
        lateral_only: false,
        lateral_ok: true,
        returning: Default::default(),
        dontexpand: 0,
    });
    for (i, c) in columns.into_iter().enumerate() {
        q.target_list.push(TargetEntry {
            expr: c.unwrap(),
            resno: i as i16 + 1,
            resname: Some(colnames[i].clone()),
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: false,
        });
    }
    q.sort_clause = ps.transform_sort_clause(&s.sort_clause, &mut q.target_list, false)?;
    ps.transform_limits(s, &mut q)?;
    q.cte_list = ps.take_cte_list();
    q.lateral = ps.lateral;
    q.rtable = ps.rtable;
    q.jointree = FromExpr {
        fromlist: ps.joinlist,
        quals: None,
    };
    collate::try_assign_query_collations(cx, &mut q)?;
    Ok(q)
}

/// `transformInsertStmt`, minus ON CONFLICT.
fn transform_insert_stmt(mut ps: ParseState, stmt: &ast::InsertStmt) -> Result<Query> {
    let cx = ps.cx;
    let mut q = empty_query(CmdType::Insert);
    if let Some(w) = &stmt.with_clause {
        ps.transform_with_clause(w)?;
    }
    let rel = &stmt.relation;
    ps.check_not_enr_target(rel)?;
    let relid = ps.range_var_relid(rel)?;
    let relname = rel.relname.clone();
    let attrs = cx.cat.columns(relid);
    // A rule's OLD and NEW belong to the SELECT of INSERT ... SELECT
    // (taken out before the target goes in).
    let general_select = stmt.select_stmt.as_ref().is_some_and(|sel| {
        sel.values_lists.is_empty()
            || !sel.sort_clause.is_empty()
            || sel.limit_count.is_some()
            || sel.limit_offset.is_some()
    });
    let mut sub_rtable = None;
    if general_select && !ps.rtable.is_empty() {
        sub_rtable = Some((
            std::mem::take(&mut ps.rtable),
            std::mem::take(&mut ps.namespace),
        ));
    }
    // The target is visible only to RETURNING (setTargetTable).
    let target = ps.add_relation(rel)?;
    let target_rti = target.rtindex;
    if let RteKind::Relation { inh, .. } = &mut ps.rtable[target_rti - 1].kind {
        *inh = false;
    }

    let icolumns = ps.check_insert_targets(&stmt.cols, &relname, attrs)?;

    let exprs: Vec<Expr> = match &stmt.select_stmt {
        None => Vec::new(),
        Some(sel)
            if !sel.values_lists.is_empty()
                && sel.sort_clause.is_empty()
                && sel.limit_count.is_none()
                && sel.limit_offset.is_none() =>
        {
            if sel.values_lists.len() == 1 {
                let l =
                    ps.insert_values(&sel.values_lists[0], true, &icolumns, &stmt.cols, attrs)?;
                ps.transform_insert_row(l, &stmt.cols, &icolumns, attrs, false)?
            } else {
                // Multi-row VALUES: each row is coerced to the target
                // columns, then read through a VALUES RTE.
                let mut lists: Vec<Vec<Expr>> = Vec::new();
                for sub in &sel.values_lists {
                    let l = ps.insert_values(sub, false, &icolumns, &stmt.cols, attrs)?;
                    if let Some(first) = lists.first()
                        && first.len() != l.len()
                    {
                        return Err(ps.pos(
                            error!(
                                sqlstate::SYNTAX_ERROR,
                                "VALUES lists must all be the same length"
                            ),
                            parser::ast::Node::List(sub.clone()).location(),
                        ));
                    }
                    lists.push(ps.transform_insert_row(l, &stmt.cols, &icolumns, attrs, true)?);
                }
                let coltypes: Vec<Oid> = lists[0].iter().map(Expr::typ).collect();
                let coltypmods: Vec<i32> = lists[0].iter().map(Expr::typmod).collect();
                let colcolls = values_collations(cx, &mut lists);
                let n = coltypes.len();
                let rti = ps.add_rte(RangeTblEntry {
                    kind: RteKind::Values {
                        lists,
                        coltypes: coltypes.clone(),
                        coltypmods: coltypmods.clone(),
                    },
                    alias: None,
                    eref: Alias {
                        aliasname: "*VALUES*".into(),
                        colnames: (1..=n)
                            .map(|i| format!("column{i}"))
                            .collect::<Vec<_>>()
                            .into(),
                    },
                    security_barrier: false,
                    security_quals: Vec::new(),
                    perm: None,
                    tablesample: None,
                });
                ps.joinlist.push(JoinNode::Rel(rti));
                let vars = (0..n)
                    .map(|i| var(rti, i as i16 + 1, coltypes[i], coltypmods[i], colcolls[i]))
                    .collect();
                ps.transform_insert_row(vars, &stmt.cols, &icolumns, attrs, false)?
            }
        }
        Some(sel) => {
            // A general SELECT becomes a subquery RTE.
            let sub = match sub_rtable.take() {
                Some((rtable, namespace)) => {
                    let mut sub = ParseState::child(&ps);
                    sub.rtable = rtable;
                    sub.namespace = namespace;
                    sub.resolve_unknowns = false;
                    transform_select(sub, sel)?
                }
                // unknown-type outputs are coerced to the target columns
                None => parse_sub_analyze(&ps, sel, None, false)?,
            };
            let mut colnames = Vec::new();
            let mut vars = Vec::new();
            for (i, te) in sub.target_list.iter().filter(|t| !t.resjunk).enumerate() {
                colnames.push(te.resname.clone().unwrap_or_default());
                // an unknown-type literal or Param is used as is, to be
                // coerced to its column
                if matches!(te.expr, Expr::Const(_) | Expr::Param(_)) && te.expr.typ() == UNKNOWN {
                    vars.push(te.expr.clone());
                    continue;
                }
                let mut v = var(
                    0,
                    i as i16 + 1,
                    te.expr.typ(),
                    te.expr.typmod(),
                    te.expr.collation(),
                );
                if let Expr::Var(v) = &mut v {
                    v.location = Loc(te.expr.location());
                }
                vars.push(v);
            }
            let name = "unnamed_subquery";
            let rti = ps.add_rte(RangeTblEntry {
                kind: RteKind::Subquery(Box::new(sub)),
                alias: None,
                eref: Alias {
                    aliasname: name.into(),
                    colnames: colnames.into(),
                },
                security_barrier: false,
                security_quals: Vec::new(),
                perm: None,
                tablesample: None,
            });
            for v in &mut vars {
                if let Expr::Var(v) = v {
                    v.varno = rti;
                }
            }
            ps.joinlist.push(JoinNode::Rel(rti));
            ps.transform_insert_row(vars, &stmt.cols, &icolumns, attrs, false)?
        }
    };
    ps.namespace = vec![target.clone()];
    q.result_relation = target_rti;
    if let Some(oc) = &stmt.on_conflict_clause {
        if oc.action == ast::OnConflictAction::Select && stmt.returning_clause.is_none() {
            return Err(ps.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "ON CONFLICT DO SELECT requires a RETURNING clause"
                ),
                oc.location,
            ));
        }
        q.on_conflict = Some(Box::new(
            ps.transform_on_conflict(oc, rel, relid, &target, attrs)?,
        ));
        ps.namespace = vec![target];
    }
    q.override_ = stmt.override_;
    // assignments to one column merge in complete_insert
    for (e, (name, attnum, _)) in exprs.into_iter().zip(&icolumns) {
        q.target_list.push(TargetEntry {
            expr: e,
            resno: *attnum,
            resname: Some(name.clone()),
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: false,
        });
    }
    let rc = ps.transform_returning(&mut q, stmt.returning_clause.as_ref(), target_rti)?;
    q.returning_list = rc;
    q.cte_list = ps.take_cte_list();
    q.rtable = std::mem::take(&mut ps.rtable);
    q.jointree = FromExpr {
        fromlist: std::mem::take(&mut ps.joinlist),
        quals: None,
    };
    collate::try_assign_query_collations(cx, &mut q)?;
    // the columns given values need INSERT (transformInsertStmt's
    // insertedCols; the rest of the target's needs come from aclchk::mark)
    q.rtable[target_rti - 1].perm = Some(std::sync::Arc::new(crate::aclchk::RelPerm {
        inserted: q.target_list.iter().map(|t| t.resno).collect(),
        ..Default::default()
    }));
    if !ps.rule_action {
        complete_insert(cx, &mut q, attrs)?;
    }
    Ok(q)
}

/// `rewriteTargetListIU` for INSERT: identity columns, defaults for the
/// columns not given, and the target list in attribute order.
pub(crate) fn complete_insert(
    cx: &Cx,
    q: &mut Query,
    attrs: &[catalog::PgAttribute],
) -> Result<()> {
    modify::merge_matched(&mut q.target_list)?;
    let ov = q.override_;
    identity::apply_insert(cx.cat, q, attrs, ov)?;
    for a in attrs.iter().filter(|a| !a.attisdropped) {
        if !q.target_list.iter().any(|t| t.resno == a.attnum)
            && let Some(e) = cx.column_default_or_domain_null(a)?
        {
            q.target_list.push(TargetEntry {
                expr: e,
                resno: a.attnum,
                resname: Some(a.attname.clone()),
                ressortgroupref: 0,
                resorigtbl: 0,
                resorigcol: 0,
                resjunk: false,
            });
        }
    }
    q.target_list.sort_by_key(|t| t.resno);
    Ok(())
}

impl ParseState<'_> {
    /// `checkInsertTargets`: the target columns as `(name, attnum,
    /// location)`, all of them for an empty column list.
    pub(crate) fn check_insert_targets(
        &self,
        cols: &[ast::ResTarget],
        relname: &str,
        attrs: &[catalog::PgAttribute],
    ) -> Result<Vec<(String, i16, i32)>> {
        let ps = self;
        let mut icolumns: Vec<(String, i16, i32)> = Vec::new(); // (name, attnum, location)
        if cols.is_empty() {
            for a in attrs.iter().filter(|a| !a.attisdropped) {
                icolumns.push((a.attname.clone(), a.attnum, -1));
            }
        } else {
            for col in cols {
                let name = col.name.clone().unwrap_or_default();
                let Some(a) = attrs.iter().find(|a| !a.attisdropped && a.attname == name) else {
                    return Err(ps.pos(
                        error!(
                            sqlstate::UNDEFINED_COLUMN,
                            "column \"%s\" of relation \"%s\" does not exist", &name, relname
                        ),
                        col.location,
                    ));
                };
                // Partial assignments (`a[1], a[2]`) may repeat a column.
                let partial = !col.indirection.is_empty();
                if icolumns
                    .iter()
                    .zip(cols)
                    .any(|(c, sc)| c.1 == a.attnum && !(partial && !sc.indirection.is_empty()))
                {
                    return Err(ps.pos(
                        error!(
                            sqlstate::DUPLICATE_COLUMN,
                            "column \"%s\" specified more than once", &name
                        ),
                        col.location,
                    ));
                }
                icolumns.push((name, a.attnum, col.location));
            }
        }
        Ok(icolumns)
    }
}

impl ParseState<'_> {
    /// One VALUES row of INSERT: `DEFAULT` is the column's default, NULL
    /// if it has none (rewriteValuesRTE).
    fn insert_values(
        &mut self,
        l: &[ast::Node],
        single: bool,
        icolumns: &[(String, i16, i32)],
        cols: &[ast::ResTarget],
        attrs: &[catalog::PgAttribute],
    ) -> Result<Vec<Expr>> {
        let mut out = Vec::new();
        for n in l {
            let i = out.len();
            // `t.*` stands for its columns
            if let ast::Node::ColumnRef(c) = n
                && matches!(c.fields.last(), Some(ast::ColumnField::AStar))
            {
                out.extend(self.expand_column_ref_star(c)?.into_iter().map(|e| e.1));
                continue;
            }
            out.push(match n {
                // `t.*` / `r.*` expand to their fields
                ast::Node::ColumnRef(c)
                    if matches!(c.fields.last(), Some(ast::ColumnField::AStar)) =>
                {
                    let kind = if single {
                        ExprKind::ValuesSingle
                    } else {
                        ExprKind::Values
                    };
                    let v = self.with_kind(kind, |ps| ps.expand_column_ref_star(c))?;
                    out.extend(v.into_iter().map(|x| x.1));
                    continue;
                }
                ast::Node::SetToDefault(sd) => {
                    if let Some(first) = cols.get(i).and_then(|c| c.indirection.first()) {
                        let msg = if matches!(first, ast::IndirectionEl::AIndices(_)) {
                            "cannot set an array element to DEFAULT"
                        } else {
                            "cannot set a subfield to DEFAULT"
                        };
                        let e = PgError::new(
                            errors::Severity::Error,
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            msg,
                            vec![],
                        );
                        return Err(self.pos(e, icolumns[i].2));
                    }
                    let a = icolumns
                        .get(i)
                        .and_then(|c| attrs.iter().find(|a| a.attnum == c.1));
                    // A multi-row VALUES keeps DEFAULT as a marker until
                    // rewriteValuesRTE (rewrite.rs), so rule actions deparse it.
                    if (!single || self.keep_default_marker)
                        && let Some(a) = a
                        && a.attgenerated == 0
                        && self
                            .cx
                            .cat
                            .rel(a.attrelid)
                            .is_some_and(|r| r.relkind != b'v')
                    {
                        out.push(Expr::NextValue(crate::nodes::NextValueExpr {
                            seqid: 0,
                            type_id: a.atttypid,
                        }));
                        continue;
                    }
                    let mut e = match a {
                        Some(a) => self.cx.default_keyword(a)?,
                        None => None,
                    }
                    .unwrap_or_else(|| null_const(UNKNOWN));
                    // the DEFAULT keyword's position, for errors about it
                    if let Expr::Const(c) = &mut e
                        && c.location.0 < 0
                    {
                        c.location = crate::nodes::Loc(sd.location);
                    }
                    e
                }
                n => self.with_kind(
                    if single {
                        ExprKind::ValuesSingle
                    } else {
                        ExprKind::Values
                    },
                    |ps| ps.transform_expr(n),
                )?,
            });
        }
        Ok(out)
    }

    /// `transformInsertRow` + `transformAssignedExpr`. `strip`: keep just
    /// the value assigned through any subscripts (multi-row VALUES).
    fn transform_insert_row(
        &mut self,
        exprs: Vec<Expr>,
        stmtcols: &[ast::ResTarget],
        icolumns: &[(String, i16, i32)],
        attrs: &[catalog::PgAttribute],
        strip: bool,
    ) -> Result<Vec<Expr>> {
        if exprs.len() > icolumns.len() {
            return Err(self.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "INSERT has more expressions than target columns"
                ),
                exprs[icolumns.len()].location(),
            ));
        }
        if !stmtcols.is_empty() && exprs.len() < icolumns.len() {
            return Err(self.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "INSERT has more target columns than expressions"
                ),
                icolumns[exprs.len()].2,
            ));
        }
        let mut out = Vec::new();
        for (i, (e, (name, attnum, loc))) in exprs.into_iter().zip(icolumns).enumerate() {
            let a = attrs.iter().find(|a| a.attnum == *attnum).unwrap();
            let ind = stmtcols.get(i).map_or(&[][..], |c| &c.indirection[..]);
            let base = Expr::Const(Const {
                consttype: a.atttypid,
                consttypmod: a.atttypmod,
                constcollid: a.attcollation,
                constlen: a.attlen,
                value: None,
                location: Loc(-1),
            });
            let mut e = self.transform_assigned_target(e, name, a, ind, base, *loc)?;
            if strip {
                // transformInsertRow: strip the top FieldStore /
                // SubscriptingRef assignments (under domain coercions)
                loop {
                    let mut sub = &mut e;
                    while let Expr::CoerceToDomain(d) = sub {
                        sub = &mut d.arg;
                    }
                    let v = match sub {
                        Expr::FieldStore(f) => f.newvals.swap_remove(0),
                        Expr::SubscriptingRef(r) if r.refassgnexpr.is_some() => {
                            r.refassgnexpr.take().unwrap()
                        }
                        _ => break,
                    };
                    e = v;
                }
            }
            out.push(e);
        }
        Ok(out)
    }

    /// `transformExpressionList` (no `*` expansion; DEFAULT unsupported).
    pub fn transform_expression_list(&mut self, l: &[ast::Node]) -> Result<Vec<Expr>> {
        let mut out = Vec::new();
        for n in l {
            match n {
                ast::Node::SetToDefault(_) => return Err(not_supported("DEFAULT in VALUES")),
                // `t.*` / `r.*` expand to their fields
                ast::Node::ColumnRef(c)
                    if matches!(c.fields.last(), Some(ast::ColumnField::AStar)) =>
                {
                    out.extend(self.expand_column_ref_star(c)?.into_iter().map(|x| x.1));
                }
                n => out.push(self.transform_expr(n)?),
            }
        }
        Ok(out)
    }

    /// Append to the range table, returning the new rtindex.
    pub fn add_rte(&mut self, rte: RangeTblEntry) -> usize {
        self.rtable.push(rte);
        self.rtable.len()
    }
}

pub(crate) fn var(
    varno: usize,
    varattno: i16,
    vartype: Oid,
    vartypmod: i32,
    varcollid: Oid,
) -> Expr {
    Expr::Var(Var {
        varno,
        varattno,
        vartype,
        vartypmod,
        varcollid,
        varnullingrels: Default::default(),
        varlevelsup: 0,
        varreturningtype: Default::default(),
        varsyn: Default::default(),
        location: Loc(-1),
    })
}

pub(crate) fn null_const(t: Oid) -> Expr {
    Expr::Const(Const {
        consttype: t,
        consttypmod: -1,
        constcollid: 0,
        constlen: -2,
        value: None,
        location: Loc(-1),
    })
}

/// Assign collations in each VALUES row; the columns' common collations.
fn values_collations(cx: &Cx, lists: &mut [Vec<Expr>]) -> Vec<Oid> {
    for l in lists.iter_mut() {
        for e in l.iter_mut() {
            collate::assign_expr_collations(cx.cat, e);
        }
    }
    (0..lists.first().map_or(0, Vec::len))
        .map(|i| {
            collate::common_collation(cx.cat, &lists.iter().map(|l| &l[i]).collect::<Vec<_>>())
        })
        .collect()
}

/// Input function call at analysis time (`stringTypeDatum`).
pub(crate) fn string_type_datum(cx: &Cx, t: Oid, s: &str, typmod: i32) -> Result<types::Datum> {
    typeio::input(&cx.io(), t, s, typmod)
}
