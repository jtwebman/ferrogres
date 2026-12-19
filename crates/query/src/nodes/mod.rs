//! Analyzed queries, expressions and plans, named after upstream's
//! `primnodes.h` (expressions), `parsenodes.h` (`Query`, `RangeTblEntry`,
//! `TargetEntry`, `SortGroupClause`) and `plannodes.h` (plans). Only the
//! fields we use are here; add upstream's as features need them.
//! Expressions read from and write to `nodeToString` text ([`read`],
//! [`out`]), the format of `pg_attrdef.adbin` and the other
//! `pg_node_tree` catalog columns.

pub mod nullingrels;
pub mod out;
pub mod read;

pub use nullingrels::NullingRels;

use parser::ast::{
    BoolExprType, BoolTestType, CoercionForm, JoinType, MinMaxOp, NullTestType, SqlValueFunctionOp,
};
use storage::Oid;
use types::Datum;

/// `C_COLLATION_OID`: the collation of `name` values.
pub const C_COLLATION_OID: Oid = 950;

/// A byte offset into the query text, -1 if unknown. Compares equal to
/// every other location, like `equal()` ignoring location fields
/// (equalfuncs.c `COMPARE_LOCATION_FIELD`), so `==` on expressions works
/// the way upstream's `equal()` does.
#[derive(Clone, Copy, Debug, Default)]
pub struct Loc(pub i32);

impl PartialEq for Loc {
    fn eq(&self, _: &Loc) -> bool {
        true
    }
}

/// An expression after parse analysis (`Expr *`). Collation fields are
/// filled in by `analyze::collate` (parse_collate.c) at the end of each
/// statement's analysis; until then they are 0.
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Var(Var),
    Const(Const),
    Func(FuncExpr),
    /// `name => arg` in a function call's arguments.
    NamedArg(Box<NamedArgExpr>),
    /// `OpExpr`, `DistinctExpr` and `NullIfExpr` (same struct upstream).
    Op(OpExpr),
    ScalarArrayOp(ScalarArrayOpExpr),
    Bool(BoolExpr),
    Relabel(RelabelType),
    /// `expr COLLATE name`.
    Collate(CollateExpr),
    CoerceViaIO(CoerceViaIO),
    /// A child table's row type converted to an ancestor's, by column name.
    ConvertRowtype(Box<ConvertRowtypeExpr>),
    ArrayCoerce(ArrayCoerceExpr),
    Case(CaseExpr),
    CaseTest(CaseTestExpr),
    Coalesce(CoalesceExpr),
    MinMax(MinMaxExpr),
    Array(ArrayExpr),
    /// `ROW(...)`.
    Row(RowExpr),
    /// `ROW(...) < ROW(...)` (`<`, `<=`, `>`, `>=` only; `=` and `<>` expand to AND/OR).
    RowCompare(Box<RowCompareExpr>),
    SubscriptingRef(Box<SubscriptingRef>),
    /// `(composite).field`; read from stored trees (deparse only so far).
    FieldSelect(Box<FieldSelect>),
    /// `FieldStore`: `arg` with fields `fieldnums` replaced by `newvals`
    /// (an INSERT/UPDATE `col.field` target). Inner levels read the old
    /// field value through a `CaseTest`.
    FieldStore(Box<FieldStore>),
    NullTest(NullTest),
    BooleanTest(BooleanTest),
    CoerceToDomain(CoerceToDomain),
    CoerceToDomainValue(CoerceToDomainValue),
    SqlValueFunction(SqlValueFunction),
    NextValue(NextValueExpr),
    Aggref(Box<Aggref>),
    /// `GROUPING(...)`.
    GroupingFunc(Box<GroupingFunc>),
    WindowFunc(Box<WindowFunc>),
    Param(Param),
    /// A subquery in an expression, as analysis leaves it.
    SubLink(Box<SubLink>),
    /// A [`SubLink`] after planning.
    SubPlan(Box<SubPlan>),
    /// `MERGE_ACTION()` in MERGE's RETURNING (`MergeSupportFunc`).
    MergeSupportFunc(MergeSupportFunc),
    /// `ReturningExpr`: a RETURNING OLD/NEW expression (a view column's
    /// definition); NULL when that row doesn't exist.
    Returning(Box<ReturningExpr>),
    CurrentOf(Box<CurrentOfExpr>),
    /// `JSON_OBJECT()` and friends (`JsonConstructorExpr`).
    JsonConstructor(Box<JsonConstructorExpr>),
    /// An argument of a SQL/JSON constructor (`JsonValueExpr`).
    JsonValueExpr(Box<JsonValueExpr>),
    /// `expr IS JSON ...` (`JsonIsPredicate`).
    JsonIsPredicate(Box<JsonIsPredicate>),
    /// JSON_EXISTS / JSON_QUERY / JSON_VALUE (`JsonExpr`).
    JsonExpr(Box<JsonExpr>),
    /// XMLELEMENT, XMLCONCAT, ..., `IS DOCUMENT` (`XmlExpr`).
    XmlExpr(Box<XmlExpr>),
}

/// `XmlExpr`. `args` holds the named arguments (XMLATTRIBUTES or XMLFOREST
/// items, one per `arg_names` entry) followed by the plain ones; upstream
/// keeps them in two lists (`named_args`, `args`).
#[derive(Clone, Debug, PartialEq)]
pub struct XmlExpr {
    pub op: parser::ast::XmlExprOp,
    /// The XML name of `NAME foo` (XMLELEMENT, XMLPI).
    pub name: Option<String>,
    pub arg_names: Vec<String>,
    pub args: Vec<Expr>,
    pub xmloption: parser::ast::XmlOptionType,
    pub indent: bool,
    /// XMLSERIALIZE's target type and typmod (else xml, -1).
    pub typ: Oid,
    pub typmod: i32,
    pub location: Loc,
}

impl XmlExpr {
    pub fn named_args(&self) -> &[Expr] {
        &self.args[..self.arg_names.len()]
    }
    pub fn plain_args(&self) -> &[Expr] {
        &self.args[self.arg_names.len()..]
    }
}

/// `JsonBehavior`: `expr` is the value (`None` for ERROR); `coerce` says to
/// coerce it to the RETURNING type at run time.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonBehavior {
    pub btype: parser::ast::JsonBehaviorType,
    pub expr: Option<Expr>,
    pub coerce: bool,
    pub location: Loc,
}

/// `JsonExpr` (JSON_TABLE's columns are built from these too).
#[derive(Clone, Debug, PartialEq)]
pub struct JsonExpr {
    pub op: parser::ast::JsonExprOp,
    pub column_name: Option<String>,
    pub formatted_expr: Expr,
    pub format: parser::ast::JsonFormat,
    pub path_spec: Expr,
    pub passing_names: Vec<String>,
    pub passing_values: Vec<Expr>,
    pub returning: JsonReturning,
    pub on_empty: Option<JsonBehavior>,
    pub on_error: Option<JsonBehavior>,
    pub use_io_coercion: bool,
    pub use_json_coercion: bool,
    pub wrapper: parser::ast::JsonWrapper,
    pub omit_quotes: bool,
    pub collation: Oid,
    pub location: Loc,
}

/// `JsonReturning`.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonReturning {
    pub format: parser::ast::JsonFormat,
    pub typid: Oid,
    pub typmod: i32,
}

/// `JsonValueExpr`: `raw_expr` as written, `formatted_expr` (if set) what is
/// evaluated.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonValueExpr {
    pub raw_expr: Expr,
    pub formatted_expr: Option<Expr>,
    pub format: parser::ast::JsonFormat,
}

/// `JsonConstructorType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonCtorType {
    Object = 1,
    Array,
    ArrayQuery,
    ObjectAgg,
    ArrayAgg,
    Parse,
    Scalar,
    Serialize,
}

/// `JsonConstructorExpr`. `func` is the executable form of aggregates and
/// `JSON_ARRAY(query)`; `coercion` (over a `CaseTest` placeholder) turns the
/// json[b] result into the RETURNING type.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonConstructorExpr {
    pub ctype: JsonCtorType,
    pub args: Vec<Expr>,
    pub func: Option<Expr>,
    pub coercion: Option<Expr>,
    pub returning: JsonReturning,
    pub absent_on_null: bool,
    pub unique: bool,
    /// JSON_ARRAY(query): the transformed subquery, kept for ruleutils.
    pub orig_query: Option<Box<Query>>,
    /// Input FORMAT of JSON_ARRAY(query).
    pub format: Option<parser::ast::JsonFormat>,
    pub location: Loc,
}

/// `JsonIsPredicate` (the format clause is dropped, as upstream does).
#[derive(Clone, Debug, PartialEq)]
pub struct JsonIsPredicate {
    pub expr: Expr,
    pub item_type: parser::ast::JsonValueType,
    pub unique_keys: bool,
    pub expr_base_type: Oid,
    pub location: Loc,
}

/// A partition's bound as `pg_class.relpartbound` stores it
/// (`PartitionBoundSpec` after `transformPartitionBound`).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PartitionBoundSpec {
    /// `h`, `l` or `r` (a default partition gets its parent's).
    pub strategy: u8,
    pub is_default: bool,
    pub modulus: i32,
    pub remainder: i32,
    pub listdatums: Vec<Const>,
    pub lowerdatums: Vec<PartitionRangeDatum>,
    pub upperdatums: Vec<PartitionRangeDatum>,
    pub location: Loc,
}

/// `PartitionRangeDatumKind`.
pub const RANGE_MINVALUE: i32 = -1;
pub const RANGE_VALUE: i32 = 0;
pub const RANGE_MAXVALUE: i32 = 1;

/// One column of a range bound: MINVALUE, a value or MAXVALUE.
#[derive(Clone, Debug, PartialEq)]
pub struct PartitionRangeDatum {
    pub kind: i32,
    pub value: Option<Const>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FieldStore {
    pub arg: Expr,
    pub newvals: Vec<Expr>,
    pub fieldnums: Vec<i16>,
    pub resulttype: Oid,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FieldSelect {
    pub arg: Expr,
    pub fieldnum: i16,
    pub resulttype: Oid,
    pub resulttypmod: i32,
    pub resultcollid: Oid,
}

/// `VarReturningType`: which row of the target a RETURNING Var reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReturningType {
    #[default]
    Default,
    Old,
    New,
}

/// The syntactic referent of a [`Var`] (`varnosyn`/`varattnosyn`): a column
/// of an aliased JOIN that the analyzer replaced by what it stands for, kept
/// so ruleutils can print `alias.col`. `(0, 0, 0)` is none. Never compared.
/// The third field is the query level, for a [`CoalesceExpr`] (a Var has
/// its own).
#[derive(Clone, Copy, Debug, Default)]
pub struct Syn(pub usize, pub i16, pub u32);

impl PartialEq for Syn {
    fn eq(&self, _: &Syn) -> bool {
        true
    }
}

/// A column of a range table entry. `varattno` < 0 is a system column.
#[derive(Clone, Debug, PartialEq)]
pub struct Var {
    /// 1-based index into `Query.rtable`.
    pub varno: usize,
    pub varattno: i16,
    pub vartype: Oid,
    pub vartypmod: i32,
    pub varcollid: Oid,
    /// The outer joins that can null this value where it is read
    /// (`varnullingrels`; see [`nullingrels`]). For a PlaceHolderVar (a
    /// Var of attno >= [`PHV_ATTNO`]) it is `phnullingrels`.
    pub varnullingrels: NullingRels,
    /// Query levels up (0 = this query), for outer references.
    pub varlevelsup: u32,
    pub varreturningtype: ReturningType,
    pub varsyn: Syn,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Const {
    pub consttype: Oid,
    pub consttypmod: i32,
    pub constcollid: Oid,
    /// `typlen` (-2 for `unknown` literals, which hold the C string bytes).
    pub constlen: i16,
    /// `None` is NULL.
    pub value: Option<Datum>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FuncExpr {
    pub funcid: Oid,
    pub funcresulttype: Oid,
    pub funcretset: bool,
    pub funcvariadic: bool,
    pub funcformat: CoercionForm,
    pub funccollid: Oid,
    pub inputcollid: Oid,
    /// The arguments given; defaults are added at execution (upstream:
    /// at plan time, `expand_function_arguments`).
    pub args: Vec<Expr>,
    pub location: Loc,
    /// A coerced merged JOIN USING column: the join's name for it (see [`Syn`]).
    pub syn: Syn,
}

/// A named-notation argument (`f(name => arg)`), kept in the call's
/// order; execution puts the arguments in parameter order (upstream: the
/// planner's `reorder_function_arguments`).
#[derive(Clone, Debug, PartialEq)]
pub struct NamedArgExpr {
    pub arg: Expr,
    pub name: String,
    /// The parameter index (0-based) it was matched to.
    pub argnumber: i32,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    Op,
    /// `IS DISTINCT FROM` (an `=` operator, result inverted, NULL-aware).
    Distinct,
    /// `NULLIF(a, b)`: `opresulttype` is the type of `a`.
    NullIf,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OpExpr {
    pub kind: OpKind,
    pub opno: Oid,
    pub opfuncid: Oid,
    pub opresulttype: Oid,
    pub opretset: bool,
    pub opcollid: Oid,
    pub inputcollid: Oid,
    pub args: Vec<Expr>,
    pub location: Loc,
}

/// `scalar op ANY/ALL (array)`; `args` = [scalar, array].
#[derive(Clone, Debug, PartialEq)]
pub struct ScalarArrayOpExpr {
    pub opno: Oid,
    pub opfuncid: Oid,
    pub use_or: bool,
    pub inputcollid: Oid,
    pub args: Vec<Expr>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoolExpr {
    pub boolop: BoolExprType,
    pub args: Vec<Expr>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RelabelType {
    pub arg: Box<Expr>,
    pub resulttype: Oid,
    pub resulttypmod: i32,
    pub resultcollid: Oid,
    pub relabelformat: CoercionForm,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CollateExpr {
    pub arg: Box<Expr>,
    pub coll_oid: Oid,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CoerceViaIO {
    pub arg: Box<Expr>,
    pub resulttype: Oid,
    pub resultcollid: Oid,
    pub coerceformat: CoercionForm,
    pub location: Loc,
}

/// `ConvertRowtypeExpr`: `arg` (a regular composite) as composite type
/// `resulttype`, columns matched by name (extra ones dropped).
#[derive(Clone, Debug, PartialEq)]
pub struct ConvertRowtypeExpr {
    pub arg: Expr,
    pub resulttype: Oid,
    pub convertformat: CoercionForm,
    pub location: Loc,
}

/// Apply `elemexpr` (over a `CaseTestExpr`) to each element of an array.
#[derive(Clone, Debug, PartialEq)]
pub struct ArrayCoerceExpr {
    pub arg: Box<Expr>,
    pub elemexpr: Box<Expr>,
    pub resulttype: Oid,
    pub resulttypmod: i32,
    pub resultcollid: Oid,
    pub coerceformat: CoercionForm,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CaseWhen {
    pub expr: Expr,
    pub result: Expr,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CaseExpr {
    pub casetype: Oid,
    pub casecollid: Oid,
    pub arg: Option<Box<Expr>>,
    pub args: Vec<CaseWhen>,
    pub defresult: Box<Expr>,
    pub location: Loc,
}

/// The value of `CaseExpr.arg` inside its WHEN tests (or the element in
/// `ArrayCoerceExpr.elemexpr`).
#[derive(Clone, Debug, PartialEq)]
pub struct CaseTestExpr {
    pub type_id: Oid,
    pub type_mod: i32,
    pub collation: Oid,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CoalesceExpr {
    pub coalescetype: Oid,
    pub coalescecollid: Oid,
    pub args: Vec<Expr>,
    pub location: Loc,
    /// The merged FULL JOIN USING column this stands for.
    pub syn: Syn,
}

/// `GREATEST(...)` / `LEAST(...)`: NULLs are ignored.
#[derive(Clone, Debug, PartialEq)]
pub struct MinMaxExpr {
    pub minmaxtype: Oid,
    pub minmaxcollid: Oid,
    pub inputcollid: Oid,
    /// `IS_GREATEST` (0) or `IS_LEAST` (1).
    pub op: MinMaxOp,
    pub args: Vec<Expr>,
    pub location: Loc,
}

/// `ROW(...)`: `row_typeid` is `record` or a composite type, in which
/// case the arguments are the type's columns (NULL for dropped ones).
#[derive(Clone, Debug, PartialEq)]
pub struct RowExpr {
    pub args: Vec<Expr>,
    pub row_typeid: Oid,
    pub row_format: CoercionForm,
    /// Field names, for `record` only.
    pub colnames: Vec<String>,
    /// The whole-row Var `(rtindex, 0, levelsup)` the analyzer expanded
    /// into this row of its columns (`makeWholeRowVar`); `(0, 0, 0)` for
    /// none. The planner nulls it above outer joins (`plan::wholerow`).
    pub wholerow: Syn,
    pub location: Loc,
}

/// Lexicographic comparison of two rows; `rctype` is the strategy
/// (1 `<`, 2 `<=`, 4 `>=`, 5 `>`), `opnos`/`opfamilies` per column.
#[derive(Clone, Debug, PartialEq)]
pub struct RowCompareExpr {
    pub rctype: i16,
    pub opnos: Vec<Oid>,
    pub opfamilies: Vec<Oid>,
    pub inputcollids: Vec<Oid>,
    pub largs: Vec<Expr>,
    pub rargs: Vec<Expr>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ArrayExpr {
    pub array_typeid: Oid,
    pub array_collid: Oid,
    pub element_typeid: Oid,
    pub elements: Vec<Expr>,
    pub multidims: bool,
    pub location: Loc,
    /// The brackets (or IN list parentheses) of the source list (-1:
    /// none): query jumbling squashes constant lists between them.
    pub list_start: Loc,
    pub list_end: Loc,
}

/// `container[...]` (fetch), or with `refassgnexpr` the container with
/// those elements replaced. `reflowerindexpr` is empty unless it's a
/// slice; `None` entries are omitted slice bounds (`a[:2]`).
#[derive(Clone, Debug, PartialEq)]
pub struct SubscriptingRef {
    pub refcontainertype: Oid,
    pub refelemtype: Oid,
    pub refrestype: Oid,
    pub reftypmod: i32,
    pub refcollid: Oid,
    pub refupperindexpr: Vec<Option<Expr>>,
    pub reflowerindexpr: Vec<Option<Expr>>,
    pub refexpr: Expr,
    pub refassgnexpr: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NullTest {
    pub arg: Box<Expr>,
    pub nulltesttype: NullTestType,
    pub argisrow: bool,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BooleanTest {
    pub arg: Box<Expr>,
    pub booltesttype: BoolTestType,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CoerceToDomain {
    pub arg: Box<Expr>,
    pub resulttype: Oid,
    pub resulttypmod: i32,
    pub resultcollid: Oid,
    pub coercionformat: CoercionForm,
    pub location: Loc,
}

/// `VALUE` in a domain's CHECK constraint.
#[derive(Clone, Debug, PartialEq)]
pub struct CoerceToDomainValue {
    pub type_id: Oid,
    pub type_mod: i32,
    pub collation: Oid,
    pub location: Loc,
}

/// `CURRENT_DATE`, `CURRENT_USER`, ...
#[derive(Clone, Debug, PartialEq)]
pub struct SqlValueFunction {
    pub op: SqlValueFunctionOp,
    pub typ: Oid,
    pub typmod: i32,
    pub location: Loc,
}

/// `CurrentOfExpr` (`WHERE CURRENT OF cursor` of UPDATE/DELETE): true for
/// the row the cursor is on. `args` are the target's ctid and tableoid
/// Vars, so the scan reads them and inheritance maps them per child.
#[derive(Clone, Debug, PartialEq)]
pub struct CurrentOfExpr {
    pub cursor_name: String,
    /// The `PARAM_EXTERN` refcursor naming the cursor instead (0: none).
    pub cursor_param: usize,
    /// The target table (`cvarno`'s relation).
    pub relid: Oid,
    pub args: Vec<Expr>,
}

/// `ReturningExpr`.
#[derive(Clone, Debug, PartialEq)]
pub struct ReturningExpr {
    /// Query levels up the RETURNING list it belongs to is.
    pub retlevelsup: u32,
    /// OLD (true) or NEW row.
    pub retold: bool,
    pub retexpr: Expr,
}

/// `MergeSupportFunc`: the MERGE action being run, as text.
#[derive(Clone, Debug, PartialEq)]
pub struct MergeSupportFunc {
    pub msftype: Oid,
    pub msfcollid: Oid,
    pub location: Loc,
}

/// `GROUPING(args)` (`GroupingFunc`): `refs` are the arguments'
/// sortgrouprefs (set by parseCheckAggregates); an int4 bitmask of the
/// arguments not grouped in the current grouping set.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupingFunc {
    pub args: Vec<Expr>,
    pub refs: Vec<u32>,
    pub agglevelsup: u32,
    pub location: Loc,
}

/// An analyzed grouping set (`GroupingSet`): `Simple` sets hold the
/// sortgrouprefs of their expressions in `refs`, the others nest sets
/// in `content`.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupingSet {
    pub kind: parser::ast::GroupingSetKind,
    pub content: Vec<GroupingSet>,
    pub refs: Vec<u32>,
    pub location: Loc,
}

/// `nextval()` of an identity column's sequence.
#[derive(Clone, Debug, PartialEq)]
pub struct NextValueExpr {
    pub seqid: Oid,
    pub type_id: Oid,
}

/// An aggregate call (`Aggref`). `args` are the aggregated arguments as
/// a target list (resno 1..); ORDER BY expressions that aren't arguments
/// follow as junk entries. Always of the current query level (no outer
/// references yet).
#[derive(Clone, Debug, PartialEq)]
pub struct Aggref {
    pub aggfnoid: Oid,
    /// An ordered-set aggregate's direct (per-group) arguments.
    pub aggdirectargs: Vec<Expr>,
    pub aggtype: Oid,
    pub aggcollid: Oid,
    pub inputcollid: Oid,
    /// Types of the non-junk `args`.
    pub aggargtypes: Vec<Oid>,
    pub args: Vec<TargetEntry>,
    pub aggorder: Vec<SortGroupClause>,
    pub aggdistinct: Vec<SortGroupClause>,
    /// FILTER (WHERE ...): rows where it isn't true are skipped.
    pub aggfilter: Option<Expr>,
    pub aggstar: bool,
    /// The last argument was given as `VARIADIC` (or collected into one).
    pub aggvariadic: bool,
    pub aggkind: u8,
    /// The planner sorted the input already (`aggpresorted`).
    pub aggpresorted: bool,
    /// The query level it aggregates over (0 = this one).
    pub agglevelsup: u32,
    pub location: Loc,
}

/// A window function call (`WindowFunc`): a real window function or an
/// aggregate (`winagg`) over window `winref` of its query's
/// `window_clause`.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowFunc {
    pub winfnoid: Oid,
    pub wintype: Oid,
    pub wincollid: Oid,
    pub inputcollid: Oid,
    pub args: Vec<Expr>,
    pub aggfilter: Option<Expr>,
    pub winref: u32,
    pub winstar: bool,
    pub winagg: bool,
    /// `NO_NULLTREATMENT`, `PARSER_IGNORE_NULLS` or `PARSER_RESPECT_NULLS`.
    pub ignore_nulls: i32,
    pub location: Loc,
}

/// An analyzed window definition (`WindowClause`). Partition and order
/// items point at target list entries like GROUP BY / ORDER BY ones.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowClause {
    pub name: Option<String>,
    pub refname: Option<String>,
    pub partition_clause: Vec<SortGroupClause>,
    pub order_clause: Vec<SortGroupClause>,
    /// `FRAMEOPTION_*` bits.
    pub frame_options: i32,
    pub start_offset: Option<Expr>,
    pub end_offset: Option<Expr>,
    /// RANGE offset: the `in_range` support functions, and the order
    /// column's collation and direction.
    pub start_in_range_func: Oid,
    pub end_in_range_func: Oid,
    pub in_range_coll: Oid,
    pub in_range_asc: bool,
    pub in_range_nulls_first: bool,
    pub winref: u32,
    pub copied_order: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamKind {
    /// A value supplied from outside the plan (`PARAM_EXTERN`): argument
    /// `paramid` (1-based) of the SQL function whose body this is.
    Extern,
    /// A value set while the plan runs (`PARAM_EXEC`): an outer reference
    /// or a subplan's output column; `paramid` indexes `ExecCx.params`.
    Exec,
    /// Output column `paramid` of the enclosing SubLink's subquery, in its
    /// `testexpr` (`PARAM_SUBLINK`; the planner turns these into `Exec`).
    Sublink,
    /// Output column `paramid & 0xFFFF` of the MULTIEXPR SubLink numbered
    /// `paramid >> 16` of the UPDATE's target list (`PARAM_MULTIEXPR`; the
    /// planner turns these into the SubPlan's column).
    MultiExpr,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    pub paramkind: ParamKind,
    pub paramid: usize,
    pub paramtype: Oid,
    pub paramtypmod: i32,
    pub paramcollid: Oid,
    pub location: Loc,
}

/// `SubLinkType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubLinkType {
    Exists,
    All,
    Any,
    /// `(a, b) op (subquery)`.
    RowCompare,
    Expr,
    /// `UPDATE SET (a, b) = (SELECT ...)`: a resjunk target entry whose
    /// output columns the [`ParamKind::MultiExpr`] Params read.
    MultiExpr,
    Array,
}

/// `SubLink`: `testexpr` compares the left side with the subquery's
/// columns (Sublink params) for ANY/ALL/ROWCOMPARE.
#[derive(Clone, Debug, PartialEq)]
pub struct SubLink {
    pub sub_link_type: SubLinkType,
    pub testexpr: Option<Expr>,
    pub subselect: Box<Query>,
    /// MULTIEXPR: its number within the target list (from 1).
    pub sub_link_id: usize,
    /// MULTIEXPR read by ON CONFLICT/MERGE (and by the planner, in place of
    /// its Params): the output column this stands for; 0 for the sublink
    /// itself.
    pub out_col: usize,
    /// `testexpr` called a volatile function before SQL functions were
    /// inlined: stock decides pull-up before inlining
    /// (`convert_ANY_sublink_to_join` before `preprocess_expression`).
    pub volatile_test: bool,
    /// Result type, typmod and collation (`exprType` etc.; fixed at
    /// analysis because ARRAY's can fail).
    pub typ: Oid,
    pub typmod: i32,
    pub collid: Oid,
    pub location: Loc,
}

/// `SubPlan`: run `plan` with `par_params` set from `args` (evaluated in
/// the outer row), per [`SubLinkType`]. Each subquery row sets `param_ids`
/// before `testexpr` is evaluated. With no `par_params` the result
/// can be computed once (an initplan upstream).
#[derive(Clone, Debug, PartialEq)]
pub struct SubPlan {
    pub sub_link_type: SubLinkType,
    pub testexpr: Option<Expr>,
    pub param_ids: Vec<usize>,
    /// MULTIEXPR: 0 for the target list's own entry (evaluates to NULL),
    /// else the output column this reads (stock reads them through Params
    /// the entry sets; here each runs the subquery, cached if uncorrelated).
    pub out_col: usize,
    pub plan: std::sync::Arc<Plan>,
    pub par_params: Vec<usize>,
    pub args: Vec<Expr>,
    /// CTEs defined inside `plan` (their state resets per run).
    pub ctes: std::ops::Range<usize>,
    /// The type of the subquery's first output column.
    pub first_col_type: Oid,
    /// EXPLAIN's name for it (`plan_name`), its creation order among the
    /// statement's subplans, and its query level (`Planned::levels`).
    pub plan_name: String,
    pub plan_id: usize,
    pub level: usize,
    pub typ: Oid,
    pub typmod: i32,
    pub collid: Oid,
    /// `useHashTable`: an uncorrelated ANY is answered by probing a hash
    /// table of the subquery's rows.
    pub use_hash_table: bool,
    /// `unknownEqFalse`: a hashed ANY may return FALSE for UNKNOWN (a
    /// top-level qual's, or an EXISTS converted to ANY).
    pub unknown_eq_false: bool,
    /// What it costs once and per evaluation (`cost_subplan`), for the
    /// scan paths' qual costs.
    pub cost: crate::plan::cost::QualCost,
    /// `AlternativeSubPlan`: a hashed ANY form of this correlated EXISTS
    /// (`convert_EXISTS_to_ANY`); the planner picks one by cost per plan
    /// node (setrefs.c `fix_alternative_subplan`). Its test is among the
    /// mutable children (translated with the rest), not the others.
    pub alt: Option<Box<SubPlan>>,
    /// `disabled_nodes` of its plan (the planner hooks' disabled nodes): an
    /// alternative or MIN/MAX InitPlan with fewer wins.
    pub disabled: u32,
}

impl RowExpr {
    /// The table whole-row Var this row of the table's columns stands for
    /// (as the analyzer expands one), with attno 1.
    pub fn table_whole_row(&self) -> Option<&Var> {
        let Some(Expr::Var(v)) = self.args.first() else {
            return None;
        };
        // a `record` row: a subquery's / CTE's whole-row Var the analyzer
        // expanded, still over that relation (not pulled up)
        let record_ok = self.wholerow.0 == v.varno && self.wholerow.2 == v.varlevelsup;
        (self.row_format == parser::ast::CoercionForm::ImplicitCast
            && (self.row_typeid != 2249 || record_ok)
            && v.varattno == 1
            && self.args.iter().enumerate().all(|(i, a)| match a {
                Expr::Var(w) => {
                    w.varno == v.varno
                        && w.varlevelsup == v.varlevelsup
                        && w.varattno as usize == i + 1
                }
                Expr::Const(c) => c.value.is_none(),
                _ => false,
            }))
        .then_some(v)
    }
}

impl Expr {
    /// `exprType` (nodeFuncs.c).
    pub fn typ(&self) -> Oid {
        match self {
            Expr::Var(v) => v.vartype,
            Expr::Const(c) => c.consttype,
            Expr::Func(f) => f.funcresulttype,
            Expr::NamedArg(n) => n.arg.typ(),
            Expr::Op(o) => o.opresulttype,
            Expr::ScalarArrayOp(_) | Expr::Bool(_) | Expr::NullTest(_) | Expr::BooleanTest(_) => {
                types::typoid::BOOL
            }
            // exprType: IS DOCUMENT is boolean, XMLSERIALIZE text, the rest xml
            Expr::XmlExpr(x) => match x.op {
                parser::ast::XmlExprOp::Document => types::typoid::BOOL,
                parser::ast::XmlExprOp::Serialize => types::typoid::TEXT,
                _ => types::typoid::XML,
            },
            Expr::Relabel(r) => r.resulttype,
            Expr::Collate(c) => c.arg.typ(),
            Expr::Returning(r) => r.retexpr.typ(),
            Expr::CoerceViaIO(c) => c.resulttype,
            Expr::ConvertRowtype(c) => c.resulttype,
            Expr::ArrayCoerce(c) => c.resulttype,
            Expr::Case(c) => c.casetype,
            Expr::CaseTest(c) => c.type_id,
            Expr::Coalesce(c) => c.coalescetype,
            Expr::MinMax(m) => m.minmaxtype,
            Expr::Array(a) => a.array_typeid,
            Expr::Row(r) => r.row_typeid,
            Expr::FieldSelect(f) => f.resulttype,
            Expr::FieldStore(f) => f.resulttype,
            Expr::RowCompare(_) => types::typoid::BOOL,
            Expr::SubscriptingRef(r) => r.refrestype,
            Expr::CoerceToDomain(c) => c.resulttype,
            Expr::CoerceToDomainValue(c) => c.type_id,
            Expr::SqlValueFunction(f) => f.typ,
            Expr::NextValue(n) => n.type_id,
            Expr::Aggref(a) => a.aggtype,
            Expr::GroupingFunc(_) => types::typoid::INT4,
            Expr::WindowFunc(w) => w.wintype,
            Expr::Param(p) => p.paramtype,
            Expr::SubLink(s) => s.typ,
            Expr::SubPlan(s) => s.typ,
            Expr::MergeSupportFunc(m) => m.msftype,
            Expr::CurrentOf(_) => types::typoid::BOOL,
            Expr::JsonConstructor(c) => c.coercion.as_ref().map_or_else(
                || {
                    c.func.as_ref().map_or(
                        if c.returning.format.format_type == parser::ast::JsonFormatType::Jsonb {
                            types::typoid::JSONB
                        } else {
                            types::typoid::JSON
                        },
                        Expr::typ,
                    )
                },
                Expr::typ,
            ),
            Expr::JsonValueExpr(j) => j.formatted_expr.as_ref().unwrap_or(&j.raw_expr).typ(),
            Expr::JsonIsPredicate(_) => types::typoid::BOOL,
            Expr::JsonExpr(j) => j.returning.typid,
        }
    }

    /// `exprTypmod` (nodeFuncs.c), for the node kinds we have.
    pub fn typmod(&self) -> i32 {
        match self {
            Expr::Var(v) => v.vartypmod,
            Expr::Const(c) => c.consttypmod,
            // A length coercion function: (arg, int4 typmod [, bool]).
            Expr::Func(f) => match f.args.get(1) {
                Some(Expr::Const(c))
                    if matches!(
                        f.funcformat,
                        CoercionForm::ExplicitCast | CoercionForm::ImplicitCast
                    ) && c.consttype == types::typoid::INT4
                        && f.args[0].typ() == f.funcresulttype =>
                {
                    c.value.as_ref().map_or(-1, |d| d.as_i32())
                }
                _ => -1,
            },
            Expr::NamedArg(n) => n.arg.typmod(),
            Expr::Relabel(r) => r.resulttypmod,
            Expr::FieldSelect(f) => f.resulttypmod,
            Expr::Collate(c) => c.arg.typmod(),
            Expr::Returning(r) => r.retexpr.typmod(),
            Expr::ArrayCoerce(c) => c.resulttypmod,
            Expr::SubscriptingRef(r) => r.reftypmod,
            Expr::CaseTest(c) => c.type_mod,
            Expr::Case(c) => {
                let t = c.defresult.typmod();
                if c.defresult.typ() == c.casetype
                    && t >= 0
                    && c.args
                        .iter()
                        .all(|w| w.result.typ() == c.casetype && w.result.typmod() == t)
                {
                    t
                } else {
                    -1
                }
            }
            Expr::Array(a) => {
                let t = a.elements.first().map_or(-1, Expr::typmod);
                let common = if a.multidims {
                    a.array_typeid
                } else {
                    a.element_typeid
                };
                if t >= 0
                    && a.elements
                        .iter()
                        .all(|e| e.typ() == common && e.typmod() == t)
                {
                    t
                } else {
                    -1
                }
            }
            Expr::Coalesce(CoalesceExpr {
                args,
                coalescetype: ty,
                ..
            })
            | Expr::MinMax(MinMaxExpr {
                args,
                minmaxtype: ty,
                ..
            }) => {
                let t = args[0].typmod();
                if t >= 0 && args.iter().all(|a| a.typ() == *ty && a.typmod() == t) {
                    t
                } else {
                    -1
                }
            }
            // Result is the first argument or NULL.
            Expr::Op(o) if o.kind == OpKind::NullIf => o.args[0].typmod(),
            Expr::CoerceToDomain(c) => c.resulttypmod,
            Expr::CoerceToDomainValue(c) => c.type_mod,
            Expr::SqlValueFunction(f) => f.typmod,
            Expr::Param(p) => p.paramtypmod,
            Expr::SubLink(s) => s.typmod,
            Expr::JsonConstructor(c) => c.coercion.as_ref().map_or(-1, Expr::typmod),
            Expr::JsonExpr(j) => j.returning.typmod,
            Expr::JsonValueExpr(j) => j.formatted_expr.as_ref().unwrap_or(&j.raw_expr).typmod(),
            Expr::SubPlan(s) => s.typmod,
            _ => -1,
        }
    }

    /// `exprCollation` (nodeFuncs.c).
    pub fn collation(&self) -> Oid {
        match self {
            Expr::Var(v) => v.varcollid,
            Expr::Const(c) => c.constcollid,
            Expr::Func(f) => f.funccollid,
            Expr::NamedArg(n) => n.arg.collation(),
            Expr::Op(o) => o.opcollid,
            // XMLSERIALIZE's text has the default collation; xml and
            // boolean have none
            Expr::XmlExpr(x) if x.op == parser::ast::XmlExprOp::Serialize => 100,
            Expr::XmlExpr(_) => 0,
            Expr::ScalarArrayOp(_)
            | Expr::Bool(_)
            | Expr::NullTest(_)
            | Expr::BooleanTest(_)
            | Expr::NextValue(_)
            | Expr::GroupingFunc(_)
            | Expr::Row(_)
            | Expr::FieldStore(_)
            | Expr::RowCompare(_) => 0,
            Expr::FieldSelect(f) => f.resultcollid,
            Expr::Relabel(r) => r.resultcollid,
            Expr::Collate(c) => c.coll_oid,
            Expr::Returning(r) => r.retexpr.collation(),
            Expr::CoerceViaIO(c) => c.resultcollid,
            Expr::ConvertRowtype(_) => 0,
            Expr::ArrayCoerce(c) => c.resultcollid,
            Expr::Case(c) => c.casecollid,
            Expr::CaseTest(c) => c.collation,
            Expr::Coalesce(c) => c.coalescecollid,
            Expr::MinMax(m) => m.minmaxcollid,
            Expr::Array(a) => a.array_collid,
            Expr::SubscriptingRef(r) => r.refcollid,
            Expr::CoerceToDomain(c) => c.resultcollid,
            Expr::CoerceToDomainValue(c) => c.collation,
            // Only the `name` ones have a collation.
            Expr::SqlValueFunction(f) if f.typ == types::typoid::NAME => C_COLLATION_OID,
            Expr::SqlValueFunction(_) => 0,
            Expr::Aggref(a) => a.aggcollid,
            Expr::WindowFunc(w) => w.wincollid,
            Expr::Param(p) => p.paramcollid,
            Expr::SubLink(s) => s.collid,
            Expr::SubPlan(s) => s.collid,
            Expr::MergeSupportFunc(m) => m.msfcollid,
            Expr::CurrentOf(_) => 0,
            Expr::JsonConstructor(c) => c
                .coercion
                .as_ref()
                .or(c.func.as_ref())
                .map_or(0, Expr::collation),
            Expr::JsonValueExpr(j) => j.formatted_expr.as_ref().unwrap_or(&j.raw_expr).collation(),
            Expr::JsonIsPredicate(_) => 0,
            Expr::JsonExpr(j) => j.collation,
        }
    }

    /// `exprLocation` (nodeFuncs.c): the leftmost known location.
    pub fn location(&self) -> i32 {
        fn leftmost(a: i32, b: i32) -> i32 {
            if a < 0 {
                b
            } else if b < 0 {
                a
            } else {
                a.min(b)
            }
        }
        let list = |l: &[Expr]| l.iter().map(Expr::location).find(|&l| l >= 0).unwrap_or(-1);
        match self {
            Expr::Var(v) => v.location.0,
            Expr::Const(c) => c.location.0,
            Expr::Func(f) => leftmost(f.location.0, list(&f.args)),
            Expr::NamedArg(n) => leftmost(n.location.0, n.arg.location()),
            Expr::Op(o) => leftmost(o.location.0, list(&o.args)),
            Expr::ScalarArrayOp(o) => leftmost(o.location.0, list(&o.args)),
            Expr::Bool(b) => leftmost(b.location.0, list(&b.args)),
            Expr::XmlExpr(x) => leftmost(x.location.0, list(x.plain_args())),
            Expr::Relabel(r) => leftmost(r.location.0, r.arg.location()),
            Expr::Collate(c) => leftmost(c.location.0, c.arg.location()),
            Expr::Returning(r) => r.retexpr.location(),
            Expr::CoerceViaIO(c) => leftmost(c.location.0, c.arg.location()),
            Expr::ConvertRowtype(c) => leftmost(c.location.0, c.arg.location()),
            Expr::ArrayCoerce(c) => leftmost(c.location.0, c.arg.location()),
            Expr::Case(c) => c.location.0,
            Expr::CaseTest(_) | Expr::NextValue(_) => -1,
            Expr::Coalesce(c) => c.location.0,
            Expr::MinMax(m) => m.location.0,
            Expr::Array(a) => a.location.0,
            Expr::Row(r) => r.location.0,
            Expr::FieldSelect(f) => f.arg.location(),
            Expr::FieldStore(f) => f.arg.location(),
            Expr::RowCompare(r) => list(&r.largs),
            Expr::SubscriptingRef(r) => r.refexpr.location(),
            Expr::NullTest(n) => leftmost(n.location.0, n.arg.location()),
            Expr::BooleanTest(n) => leftmost(n.location.0, n.arg.location()),
            Expr::CoerceToDomain(c) => leftmost(c.location.0, c.arg.location()),
            Expr::CoerceToDomainValue(c) => c.location.0,
            Expr::SqlValueFunction(f) => f.location.0,
            Expr::Aggref(a) => a.location.0,
            Expr::GroupingFunc(g) => g.location.0,
            Expr::WindowFunc(w) => w.location.0,
            Expr::Param(p) => p.location.0,
            // exprLocation of a SubLink: the leftmost of it and its testexpr.
            Expr::SubLink(s) => {
                leftmost(s.location.0, s.testexpr.as_ref().map_or(-1, Expr::location))
            }
            Expr::SubPlan(s) => s.testexpr.as_ref().map_or(-1, Expr::location),
            Expr::MergeSupportFunc(m) => m.location.0,
            Expr::CurrentOf(_) => -1,
            Expr::JsonConstructor(c) => leftmost(c.location.0, -1),
            Expr::JsonValueExpr(j) => j.raw_expr.location(),
            Expr::JsonIsPredicate(p) => p.location.0,
            Expr::JsonExpr(j) => j.location.0,
        }
    }

    /// The direct sub-expressions.
    pub fn children(&self) -> Kids<std::slice::Iter<'_, Expr>> {
        let v: Vec<&Expr> = match self {
            Expr::Var(_)
            | Expr::Const(_)
            | Expr::CaseTest(_)
            | Expr::CoerceToDomainValue(_)
            | Expr::SqlValueFunction(_)
            | Expr::Param(_)
            | Expr::MergeSupportFunc(_)
            | Expr::NextValue(_) => return Kids::One(None),
            Expr::CurrentOf(c) => return Kids::Slice(c.args.iter()),
            Expr::XmlExpr(x) => return Kids::Slice(x.args.iter()),
            Expr::SubLink(s) => s.testexpr.iter().collect(),
            Expr::SubPlan(s) => s.testexpr.iter().chain(&s.args).collect(),
            Expr::Func(f) => return Kids::Slice(f.args.iter()),
            Expr::NamedArg(n) => return Kids::One(Some(&n.arg)),
            Expr::Op(o) => return Kids::Slice(o.args.iter()),
            Expr::ScalarArrayOp(o) => return Kids::Slice(o.args.iter()),
            Expr::Bool(b) => return Kids::Slice(b.args.iter()),
            Expr::Relabel(r) => return Kids::One(Some(&*r.arg)),
            Expr::Collate(c) => return Kids::One(Some(&*c.arg)),
            Expr::Returning(r) => return Kids::One(Some(&r.retexpr)),
            Expr::CoerceViaIO(c) => return Kids::One(Some(&*c.arg)),
            Expr::ConvertRowtype(c) => return Kids::One(Some(&c.arg)),
            Expr::ArrayCoerce(c) => vec![&c.arg, &c.elemexpr],
            Expr::Case(c) => {
                let mut v: Vec<&Expr> = c.arg.iter().map(|a| &**a).collect();
                for w in &c.args {
                    v.push(&w.expr);
                    v.push(&w.result);
                }
                v.push(&c.defresult);
                v
            }
            Expr::Coalesce(c) => return Kids::Slice(c.args.iter()),
            Expr::MinMax(m) => return Kids::Slice(m.args.iter()),
            Expr::Array(a) => return Kids::Slice(a.elements.iter()),
            Expr::Row(r) => return Kids::Slice(r.args.iter()),
            Expr::FieldSelect(f) => return Kids::One(Some(&f.arg)),
            Expr::FieldStore(f) => std::iter::once(&f.arg).chain(&f.newvals).collect(),
            Expr::RowCompare(r) => r.largs.iter().chain(&r.rargs).collect(),
            Expr::SubscriptingRef(r) => r
                .refupperindexpr
                .iter()
                .chain(&r.reflowerindexpr)
                .flatten()
                .chain([&r.refexpr])
                .chain(&r.refassgnexpr)
                .collect(),
            Expr::NullTest(n) => return Kids::One(Some(&*n.arg)),
            Expr::BooleanTest(n) => return Kids::One(Some(&*n.arg)),
            Expr::CoerceToDomain(c) => return Kids::One(Some(&*c.arg)),
            Expr::Aggref(a) => a
                .aggdirectargs
                .iter()
                .chain(a.args.iter().map(|t| &t.expr))
                .chain(&a.aggfilter)
                .collect(),
            Expr::GroupingFunc(g) => return Kids::Slice(g.args.iter()),
            Expr::WindowFunc(w) => w.args.iter().chain(&w.aggfilter).collect(),
            Expr::JsonConstructor(c) => c.args.iter().chain(&c.func).chain(&c.coercion).collect(),
            Expr::JsonValueExpr(j) => [&j.raw_expr].into_iter().chain(&j.formatted_expr).collect(),
            Expr::JsonIsPredicate(p) => return Kids::One(Some(&p.expr)),
            Expr::JsonExpr(j) => [&j.formatted_expr, &j.path_spec]
                .into_iter()
                .chain(&j.passing_values)
                .chain(j.on_empty.iter().filter_map(|b| b.expr.as_ref()))
                .chain(j.on_error.iter().filter_map(|b| b.expr.as_ref()))
                .collect(),
        };
        Kids::Vec(v.into_iter())
    }

    /// `f` on each of [`children`](Self::children), in order, without
    /// collecting them (the common nodes; the tree walkers run per
    /// statement).
    #[inline]
    pub fn for_each_child<'a>(&'a self, f: impl FnMut(&'a Expr)) {
        self.children().for_each(f)
    }

    /// The direct sub-expressions, mutable (in [`children`](Self::children) order).
    pub fn children_mut(&mut self) -> Kids<std::slice::IterMut<'_, Expr>> {
        let v: Vec<&mut Expr> = match self {
            Expr::Var(_)
            | Expr::Const(_)
            | Expr::CaseTest(_)
            | Expr::CoerceToDomainValue(_)
            | Expr::SqlValueFunction(_)
            | Expr::Param(_)
            | Expr::MergeSupportFunc(_)
            | Expr::NextValue(_) => return Kids::One(None),
            Expr::CurrentOf(c) => return Kids::Slice(c.args.iter_mut()),
            Expr::XmlExpr(x) => return Kids::Slice(x.args.iter_mut()),
            Expr::SubLink(s) => s.testexpr.iter_mut().collect(),
            Expr::SubPlan(s) => {
                let s = &mut **s;
                (s.testexpr.iter_mut().chain(&mut s.args))
                    .chain(s.alt.iter_mut().flat_map(|a| a.testexpr.iter_mut()))
                    .collect()
            }
            Expr::Func(f) => return Kids::Slice(f.args.iter_mut()),
            Expr::NamedArg(n) => return Kids::One(Some(&mut n.arg)),
            Expr::Op(o) => return Kids::Slice(o.args.iter_mut()),
            Expr::ScalarArrayOp(o) => return Kids::Slice(o.args.iter_mut()),
            Expr::Bool(b) => return Kids::Slice(b.args.iter_mut()),
            Expr::Relabel(r) => return Kids::One(Some(&mut *r.arg)),
            Expr::Collate(c) => return Kids::One(Some(&mut *c.arg)),
            Expr::Returning(r) => return Kids::One(Some(&mut r.retexpr)),
            Expr::CoerceViaIO(c) => return Kids::One(Some(&mut *c.arg)),
            Expr::ConvertRowtype(c) => return Kids::One(Some(&mut c.arg)),
            Expr::ArrayCoerce(c) => vec![&mut c.arg, &mut c.elemexpr],
            Expr::Case(c) => {
                let mut v: Vec<&mut Expr> = c.arg.iter_mut().map(|a| &mut **a).collect();
                for w in &mut c.args {
                    v.push(&mut w.expr);
                    v.push(&mut w.result);
                }
                v.push(&mut c.defresult);
                v
            }
            Expr::Coalesce(c) => return Kids::Slice(c.args.iter_mut()),
            Expr::MinMax(m) => return Kids::Slice(m.args.iter_mut()),
            Expr::Array(a) => return Kids::Slice(a.elements.iter_mut()),
            Expr::Row(r) => return Kids::Slice(r.args.iter_mut()),
            Expr::FieldSelect(f) => return Kids::One(Some(&mut f.arg)),
            Expr::FieldStore(f) => std::iter::once(&mut f.arg).chain(&mut f.newvals).collect(),
            Expr::RowCompare(r) => {
                let r = &mut **r;
                r.largs.iter_mut().chain(&mut r.rargs).collect()
            }
            Expr::SubscriptingRef(r) => {
                let r = &mut **r;
                r.refupperindexpr
                    .iter_mut()
                    .chain(&mut r.reflowerindexpr)
                    .flatten()
                    .chain([&mut r.refexpr])
                    .chain(&mut r.refassgnexpr)
                    .collect()
            }
            Expr::NullTest(n) => return Kids::One(Some(&mut *n.arg)),
            Expr::BooleanTest(n) => return Kids::One(Some(&mut *n.arg)),
            Expr::CoerceToDomain(c) => return Kids::One(Some(&mut *c.arg)),
            Expr::Aggref(a) => {
                let a = &mut **a;
                a.aggdirectargs
                    .iter_mut()
                    .chain(a.args.iter_mut().map(|t| &mut t.expr))
                    .chain(&mut a.aggfilter)
                    .collect()
            }
            Expr::GroupingFunc(g) => return Kids::Slice(g.args.iter_mut()),
            Expr::WindowFunc(w) => {
                let w = &mut **w;
                w.args.iter_mut().chain(&mut w.aggfilter).collect()
            }
            Expr::JsonConstructor(c) => {
                let c = &mut **c;
                c.args
                    .iter_mut()
                    .chain(&mut c.func)
                    .chain(&mut c.coercion)
                    .collect()
            }
            Expr::JsonValueExpr(j) => {
                let j = &mut **j;
                [&mut j.raw_expr]
                    .into_iter()
                    .chain(&mut j.formatted_expr)
                    .collect()
            }
            Expr::JsonIsPredicate(p) => return Kids::One(Some(&mut p.expr)),
            Expr::JsonExpr(j) => {
                let j = &mut **j;
                [&mut j.formatted_expr, &mut j.path_spec]
                    .into_iter()
                    .chain(&mut j.passing_values)
                    .chain(j.on_empty.iter_mut().filter_map(|b| b.expr.as_mut()))
                    .chain(j.on_error.iter_mut().filter_map(|b| b.expr.as_mut()))
                    .collect()
            }
        };
        Kids::Vec(v.into_iter())
    }

    /// The first aggregate call in the tree, depth first (`locate_agg_of_level`).
    pub fn first_agg(&self) -> Option<&Aggref> {
        if let Expr::Aggref(a) = self {
            return Some(a);
        }
        self.children().into_iter().find_map(Expr::first_agg)
    }

    /// Every `Var` in the tree, depth first, left to right.
    /// Whether the tree has a `Var` ([`vars`](Self::vars) non-empty), without
    /// collecting them.
    pub fn has_vars(&self) -> bool {
        matches!(self, Expr::Var(_)) || self.children().any(Expr::has_vars)
    }

    pub fn vars(&self) -> VarList<'_> {
        let mut out = VarList::default();
        fn walk<'a>(e: &'a Expr, out: &mut VarList<'a>) {
            if let Expr::Var(v) = e {
                out.push(v);
            }
            e.for_each_child(|c| walk(c, out));
        }
        walk(self, &mut out);
        out
    }
}

/// [`Expr::vars`]' list: up to 8 in place, no allocation for the usual
/// expression (P5-36c: the planner asks for every qual's Vars, often
/// several times).
pub struct VarList<'a> {
    head: [&'a Var; 8],
    len: usize,
    /// All of them once there are more than fit in `head`.
    spill: Vec<&'a Var>,
}

/// `VarList::head`'s filler.
static NO_VAR: Var = Var {
    varno: 0,
    varattno: 0,
    vartype: 0,
    vartypmod: -1,
    varcollid: 0,
    varnullingrels: nullingrels::NullingRels(std::collections::BTreeSet::new()),
    varlevelsup: 0,
    varreturningtype: ReturningType::Default,
    varsyn: Syn(0, 0, 0),
    location: Loc(-1),
};

impl Default for VarList<'_> {
    fn default() -> Self {
        VarList {
            head: [&NO_VAR; 8],
            len: 0,
            spill: Vec::new(),
        }
    }
}

impl<'a> VarList<'a> {
    fn push(&mut self, v: &'a Var) {
        if self.spill.is_empty() && self.len < self.head.len() {
            self.head[self.len] = v;
            self.len += 1;
            return;
        }
        if self.spill.is_empty() {
            self.spill.extend_from_slice(&self.head[..self.len]);
            self.len = 0;
        }
        self.spill.push(v);
    }
}

impl<'a> std::ops::Deref for VarList<'a> {
    type Target = [&'a Var];
    fn deref(&self) -> &[&'a Var] {
        match self.spill.is_empty() {
            true => &self.head[..self.len],
            false => &self.spill,
        }
    }
}

impl<'a> IntoIterator for VarList<'a> {
    type Item = &'a Var;
    type IntoIter = std::iter::Chain<
        std::iter::Take<std::array::IntoIter<&'a Var, 8>>,
        std::vec::IntoIter<&'a Var>,
    >;
    fn into_iter(self) -> Self::IntoIter {
        self.head.into_iter().take(self.len).chain(self.spill)
    }
}

impl<'s, 'a> IntoIterator for &'s VarList<'a> {
    type Item = &'s &'a Var;
    type IntoIter = std::slice::Iter<'s, &'a Var>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// [`Expr::children`] / [`Expr::children_mut`]: the common nodes'
/// children without collecting them into a Vec (the tree walkers run
/// many times per statement).
pub enum Kids<I: Iterator> {
    One(Option<I::Item>),
    Slice(I),
    Vec(std::vec::IntoIter<I::Item>),
}

impl<I: Iterator> Iterator for Kids<I> {
    type Item = I::Item;
    #[inline]
    fn next(&mut self) -> Option<I::Item> {
        match self {
            Kids::One(o) => o.take(),
            Kids::Slice(i) => i.next(),
            Kids::Vec(v) => v.next(),
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Kids::One(o) => (o.is_some() as usize, Some(o.is_some() as usize)),
            Kids::Slice(i) => i.size_hint(),
            Kids::Vec(v) => v.size_hint(),
        }
    }
}

impl<I: DoubleEndedIterator> DoubleEndedIterator for Kids<I> {
    fn next_back(&mut self) -> Option<I::Item> {
        match self {
            Kids::One(o) => o.take(),
            Kids::Slice(i) => i.next_back(),
            Kids::Vec(v) => v.next_back(),
        }
    }
}

impl<I: ExactSizeIterator> ExactSizeIterator for Kids<I> {}

/// `CmdType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmdType {
    Select,
    Insert,
    Update,
    Delete,
    Merge,
}

/// A table alias with optional column aliases (`Alias`).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Alias {
    pub aliasname: String,
    /// Shared: the query is copied per planning level and the parse state
    /// keeps a copy of every entry's names (`Arc::make_mut` to change).
    pub colnames: std::sync::Arc<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RteKind {
    /// `inh`: the table's inheritance children are scanned too (no
    /// `ONLY`).
    Relation {
        relid: Oid,
        relkind: u8,
        inh: bool,
    },
    Subquery(Box<Query>),
    /// `joinaliasvars`: what each join output column is.
    Join {
        jointype: JoinType,
        aliasvars: Vec<Expr>,
    },
    Values {
        lists: Vec<Vec<Expr>>,
        coltypes: Vec<Oid>,
        coltypmods: Vec<i32>,
    },
    /// Functions in FROM (`ROWS FROM (...)` has several), each with its
    /// result column count; then the ordinality column if asked for.
    Function {
        functions: Vec<RangeTblFunction>,
        ordinality: bool,
    },
    /// JSON_TABLE (`RTE_TABLEFUNC`).
    TableFunc(Box<TableFunc>),
    /// A trigger's transition table (`RTE_NAMEDTUPLESTORE`), read from
    /// the session's registered ones at run time.
    Enr {
        name: String,
        coltypes: Vec<Oid>,
        coltypmods: Vec<i32>,
    },
    /// A reference to WITH query `ctename` of the query `levelsup` levels
    /// up; `self_reference` inside its own recursive term.
    Cte {
        ctename: String,
        levelsup: u32,
        self_reference: bool,
    },
    /// `RTE_GROUP` (parseCheckAggregates adds it last): the GROUP BY
    /// expressions, in `group_clause` order. Outside aggregate arguments
    /// the target list and HAVING read them as this entry's Vars, which
    /// the planner replaces by `exprs` after preprocessing
    /// ([`Query::flatten_group_vars`]).
    Group {
        exprs: Vec<Expr>,
    },
}

/// `CTEMaterialize`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CteMaterialize {
    Default,
    Always,
    Never,
}

/// An analyzed WITH item (`CommonTableExpr`).
#[derive(Clone, Debug, PartialEq)]
pub struct CommonTableExpr {
    pub ctename: String,
    pub materialized: CteMaterialize,
    pub recursive: bool,
    /// References other than its own recursive self-reference.
    pub refcount: usize,
    pub query: Query,
    pub colnames: Vec<String>,
    pub coltypes: Vec<Oid>,
    pub coltypmods: Vec<i32>,
    pub colcollations: Vec<Oid>,
    /// The WITH item's column alias list.
    pub aliascolnames: Vec<String>,
    pub search_clause: Option<CteSearchClause>,
    pub cycle_clause: Option<CteCycleClause>,
}

/// `CTESearchClause`.
#[derive(Clone, Debug, PartialEq)]
pub struct CteSearchClause {
    pub col_list: Vec<String>,
    pub breadth_first: bool,
    pub seq_column: String,
    pub location: Loc,
}

/// `CTECycleClause` (the `mark_*` fields as analysis sets them).
#[derive(Clone, Debug, PartialEq)]
pub struct CteCycleClause {
    pub col_list: Vec<String>,
    pub mark_column: String,
    pub mark_value: Expr,
    pub mark_default: Expr,
    pub path_column: String,
    pub location: Loc,
    pub mark_type: Oid,
    pub mark_typmod: i32,
    pub mark_collation: Oid,
    /// The `<>` operator of the mark type.
    pub mark_neop: Oid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetOpKind {
    Union,
    Intersect,
    Except,
}

/// One side of a [`SetOperationStmt`]: a leaf subquery (range table
/// index) or a nested operation.
#[derive(Clone, Debug, PartialEq)]
pub enum SetOpChild {
    Leaf(usize),
    Op(Box<SetOperationStmt>),
}

/// `varno` of a set operation child's output columns in
/// [`SetOperationStmt::larg_tlist`] / `rarg_tlist`.
pub const SETOP_VARNO: usize = usize::MAX / 2;

/// `SetOperationStmt`. `larg_tlist`/`rarg_tlist` convert each child's
/// output columns (Vars `(SETOP_VARNO, n)` of the child's types) to
/// `col_types` (generate_setop_tlist's coercions, done at analysis here).
#[derive(Clone, Debug, PartialEq)]
pub struct SetOperationStmt {
    pub op: SetOpKind,
    pub all: bool,
    pub larg: SetOpChild,
    pub rarg: SetOpChild,
    pub col_types: Vec<Oid>,
    pub col_typmods: Vec<i32>,
    pub col_collations: Vec<Oid>,
    /// Equality/ordering per column, unless UNION ALL.
    pub group_clauses: Vec<SortGroupClause>,
    pub larg_tlist: Vec<Expr>,
    pub rarg_tlist: Vec<Expr>,
}

/// `TableFunc` (JSON_TABLE, XMLTABLE). For JSON_TABLE `docexpr` is a `JsonExpr` with op `Table`
/// (the context item and PASSING arguments); `colvalexprs` has one entry per
/// column, `None` for FOR ORDINALITY. `passingvalexprs` of stock is
/// `docexpr`'s `passing_values`.
#[derive(Clone, Debug, PartialEq)]
pub struct TableFunc {
    pub docexpr: Expr,
    pub colnames: Vec<String>,
    pub coltypes: Vec<Oid>,
    pub coltypmods: Vec<i32>,
    pub colcollations: Vec<Oid>,
    pub colvalexprs: Vec<Option<Expr>>,
    pub plan: TableFuncPlan,
    /// LATERAL written, or the expressions read other FROM items.
    pub lateral: bool,
    pub location: Loc,
}

/// What a [`TableFunc`] is (`functype`): JSON_TABLE's path plan, or
/// XMLTABLE's parts (`docexpr` is then the PASSING value, an `xml`, and
/// `colvalexprs` is empty).
#[derive(Clone, Debug, PartialEq)]
pub enum TableFuncPlan {
    Json(JsonTablePlan),
    Xml(Box<XmlTable>),
}

/// XMLTABLE's fields of stock's `TableFunc`.
#[derive(Clone, Debug, PartialEq)]
pub struct XmlTable {
    pub ns_uris: Vec<Expr>,
    /// `None` for DEFAULT.
    pub ns_names: Vec<Option<String>>,
    pub rowexpr: Expr,
    /// PATH, one per column (`None`: none given, or FOR ORDINALITY).
    pub colexprs: Vec<Option<Expr>>,
    pub coldefexprs: Vec<Option<Expr>>,
    pub notnulls: Vec<bool>,
    /// The FOR ORDINALITY column, -1 for none.
    pub ordinalitycol: i32,
}

impl XmlTable {
    fn exprs(&self) -> impl Iterator<Item = &Expr> {
        (self.ns_uris.iter())
            .chain(std::iter::once(&self.rowexpr))
            .chain(self.colexprs.iter().flatten())
            .chain(self.coldefexprs.iter().flatten())
    }
    fn exprs_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        (self.ns_uris.iter_mut())
            .chain(std::iter::once(&mut self.rowexpr))
            .chain(self.colexprs.iter_mut().flatten())
            .chain(self.coldefexprs.iter_mut().flatten())
    }
}

/// `JsonTablePlan`.
#[derive(Clone, Debug, PartialEq)]
pub enum JsonTablePlan {
    PathScan(JsonTablePathScan),
    /// Union of the rows of two sibling NESTED paths.
    SiblingJoin(Box<JsonTablePlan>, Box<JsonTablePlan>),
}

/// `JsonTablePathScan`; `path` is a jsonpath `Const`, `col_min..=col_max`
/// the `colvalexprs` this path computes (-1 for none).
#[derive(Clone, Debug, PartialEq)]
pub struct JsonTablePathScan {
    pub path: Const,
    pub name: String,
    pub error_on_error: bool,
    pub child: Option<Box<JsonTablePlan>>,
    pub col_min: i32,
    pub col_max: i32,
}

impl TableFunc {
    /// Every expression, for walkers.
    pub fn exprs(&self) -> impl Iterator<Item = &Expr> {
        let xml = match &self.plan {
            TableFuncPlan::Xml(x) => Some(x.exprs()),
            TableFuncPlan::Json(_) => None,
        };
        std::iter::once(&self.docexpr)
            .chain(self.colvalexprs.iter().flatten())
            .chain(xml.into_iter().flatten())
    }

    /// Reads columns of other FROM items.
    pub fn is_lateral(&self) -> bool {
        self.exprs()
            .any(|e| e.vars().iter().any(|v| v.varlevelsup == 0))
    }

    pub fn exprs_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        let xml = match &mut self.plan {
            TableFuncPlan::Xml(x) => Some(x.exprs_mut()),
            TableFuncPlan::Json(_) => None,
        };
        std::iter::once(&mut self.docexpr)
            .chain(self.colvalexprs.iter_mut().flatten())
            .chain(xml.into_iter().flatten())
    }
}

/// One function of a [`RteKind::Function`].
#[derive(Clone, Debug, PartialEq)]
pub struct RangeTblFunction {
    pub funcexpr: Expr,
    pub colcount: usize,
    /// The column definition list of a function returning `record`:
    /// (name, type, typmod). Not kept in stored trees.
    pub coldefs: Vec<(String, Oid, i32)>,
}

/// `RangeTblEntry`. `eref.colnames` has one entry per column, `""` for a
/// dropped one.
#[derive(Clone, Debug, PartialEq)]
pub struct RangeTblEntry {
    pub kind: RteKind,
    pub alias: Option<Alias>,
    pub eref: Alias,
    /// A subquery from a `security_barrier` view: not pulled up, and only
    /// leakproof quals are pushed into it.
    pub security_barrier: bool,
    /// `securityQuals`: quals that must run before any other qual on this
    /// relation that isn't leakproof, innermost (lowest security level)
    /// first: a security_barrier view's WHERE on its base relation, and
    /// later row-level security policies.
    pub security_quals: Vec<Expr>,
    /// `RTEPermissionInfo` of a relation entry ([`crate::aclchk::mark`]);
    /// kept when a view's entry becomes its subquery, so the view itself
    /// is still checked.
    pub perm: Option<std::sync::Arc<crate::aclchk::RelPerm>>,
    /// `TABLESAMPLE` of a relation entry.
    pub tablesample: Option<Box<TableSampleClause>>,
}

impl RangeTblEntry {
    /// An entry with no security barrier quals.
    pub fn new(kind: RteKind, alias: Option<Alias>, eref: Alias) -> Self {
        RangeTblEntry {
            kind,
            alias,
            eref,
            security_barrier: false,
            security_quals: Vec::new(),
            perm: None,
            tablesample: None,
        }
    }
}

/// `TableSampleClause`: the sampling method's handler (`system` or
/// `bernoulli`), its arguments (the percentage, as `real`) and the
/// REPEATABLE seed (`double precision`).
#[derive(Clone, Debug, PartialEq)]
pub struct TableSampleClause {
    pub tsmhandler: Oid,
    pub args: Vec<Expr>,
    pub repeatable: Option<Expr>,
    /// The planner's sample fraction (`SampleScanGetSampleSize`'s
    /// `samplefract`), set on a Sample Scan's copy only.
    pub fract: Option<f32>,
}

impl TableSampleClause {
    pub fn exprs(&self) -> impl Iterator<Item = &Expr> {
        self.args.iter().chain(&self.repeatable)
    }

    pub fn exprs_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        self.args.iter_mut().chain(&mut self.repeatable)
    }
}

/// `ForeignScan`'s wrapper part: a [`Plan::SeqScan`] with one reads the
/// foreign table's rows through its wrapper ([`crate::fdw`]).
#[derive(Clone, Debug, PartialEq)]
pub struct ForeignScan {
    /// `fdw_private`, from `GetForeignPlan`.
    pub private: Vec<String>,
    /// `fdw_exprs`: expressions the wrapper evaluates when the scan
    /// starts (postgres_fdw's `$n` parameters).
    pub exprs: Vec<Expr>,
    /// UPDATE or DELETE: the scan modifies the table itself, remotely
    /// (`PlanDirectModify`; `fdw_private` is then the wrapper's own).
    pub operation: Option<CmdType>,
    /// The quals the wrapper checks itself (`fdw_recheck_quals`).
    pub remote: Vec<Expr>,
    /// The wrapper's estimates (startup and total cost, rows) where it
    /// took the ORDER BY or LIMIT above the scan too.
    pub cost: Option<(f64, f64, f64)>,
    /// The remote query has an ORDER BY (the scan's pathkeys).
    pub sorted: bool,
    /// A sorted scan of a table: its sort keys (expression, sort
    /// operator, NULLS FIRST), the wrapper's path's pathkeys.
    pub keys: Vec<(Expr, Oid, bool)>,
    /// The locking clause of the rows it reads (`" FOR UPDATE"`, `" FOR
    /// SHARE"` or empty).
    pub lock: &'static str,
    /// `Plan.async_capable`: an Append runs it asynchronously ("Async
    /// Foreign Scan"; [`crate::fdw::mark_async_append`]).
    pub async_capable: bool,
    /// The table's columns it fetches (`GetForeignPlan`'s reltarget; 0:
    /// the whole row): a sorted variant is planned on the same.
    pub attrs: Vec<i16>,
    /// `checkAsUser`: the user it reads the table as (a view's owner; 0:
    /// the current user).
    pub user: Oid,
    /// Its columns' range table names ([`ext::fdw::ScanDesc::columns`];
    /// set when its query level is planned: `crate::fdw::name_columns`).
    pub names: Vec<Option<ext::fdw::ColumnName>>,
}

/// A node of the join tree (`RangeTblRef` or `JoinExpr`).
#[derive(Clone, Debug, PartialEq)]
pub enum JoinNode {
    Rel(usize),
    Join(Box<JoinTree>),
}

/// An analyzed `JoinExpr`.
#[derive(Clone, Debug, PartialEq)]
pub struct JoinTree {
    pub jointype: JoinType,
    pub larg: JoinNode,
    pub rarg: JoinNode,
    pub quals: Option<Expr>,
    /// Its own (join) range table entry.
    pub rtindex: usize,
    pub info: JoinInfo,
}

/// What ruleutils needs of a join besides its quals: `JoinExpr`'s
/// `usingClause`, `isNatural`, `join_using_alias` and the join RTE's
/// `joinmergedcols`, `joinleftcols`, `joinrightcols`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct JoinInfo {
    pub using: Vec<String>,
    pub natural: bool,
    pub using_alias: Option<Alias>,
    pub mergedcols: usize,
    /// Input column numbers: the merged columns, then the left-only (right)
    /// ones.
    pub leftcols: Vec<usize>,
    pub rightcols: Vec<usize>,
}

/// `FromExpr`: the FROM list (implicitly cross-joined) and WHERE.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct FromExpr {
    pub fromlist: Vec<JoinNode>,
    pub quals: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TargetEntry {
    pub expr: Expr,
    /// 1-based position (the target column's attnum for INSERT).
    pub resno: i16,
    pub resname: Option<String>,
    /// Nonzero if referenced by a sort or group clause.
    pub ressortgroupref: u32,
    /// The table and column a plain column reference comes from (for
    /// RowDescription), else 0.
    pub resorigtbl: Oid,
    pub resorigcol: i16,
    /// Not part of the output (e.g. an ORDER BY expression not in the list).
    pub resjunk: bool,
}

/// An ORDER BY, GROUP BY or DISTINCT item (`SortGroupClause`). GROUP BY
/// and DISTINCT items sort by `<` (0 if the type has no ordering).
#[derive(Clone, Debug, PartialEq)]
pub struct SortGroupClause {
    pub tle_sort_group_ref: u32,
    pub eqop: Oid,
    /// The `<` or `>` operator to sort by.
    pub sortop: Oid,
    pub nulls_first: bool,
}

/// An analyzed statement.
#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub command_type: CmdType,
    /// INSERT's OVERRIDING clause.
    pub override_: parser::ast::OverridingKind,
    pub rtable: Vec<RangeTblEntry>,
    pub jointree: FromExpr,
    pub target_list: Vec<TargetEntry>,
    pub sort_clause: Vec<SortGroupClause>,
    pub group_clause: Vec<SortGroupClause>,
    /// GROUPING SETS / ROLLUP / CUBE (`groupingSets`, unexpanded).
    pub grouping_sets: Vec<GroupingSet>,
    /// GROUP BY DISTINCT.
    pub group_distinct: bool,
    pub having_qual: Option<Expr>,
    /// The target list or HAVING has aggregate calls.
    pub has_aggs: bool,
    pub limit_offset: Option<Expr>,
    pub limit_count: Option<Expr>,
    /// FETCH FIRST ... WITH TIES (`limitOption` is `LIMIT_OPTION_WITH_TIES`).
    pub limit_with_ties: bool,
    /// rtindex of the INSERT/UPDATE/DELETE target, else 0.
    pub result_relation: usize,
    /// RETURNING: expressions over the target relation's columns (Vars
    /// with `varno == result_relation`; system columns `ctid`, `tableoid`).
    pub returning_list: Vec<TargetEntry>,
    /// The names OLD and NEW go by in RETURNING (`returningOldAlias`,
    /// `returningNewAlias`).
    pub returning_old_alias: Option<String>,
    pub returning_new_alias: Option<String>,
    /// SELECT DISTINCT [ON]: the target entries made distinct.
    pub distinct_clause: Vec<SortGroupClause>,
    pub has_distinct_on: bool,
    /// A SQL-standard function body's RETURN.
    pub is_return: bool,
    /// UNION/INTERSECT/EXCEPT: the leaves are subquery range table entries
    /// and the target list is Vars of the leftmost one.
    pub set_operations: Option<Box<SetOperationStmt>>,
    /// WITH items.
    pub cte_list: Vec<CommonTableExpr>,
    /// The target list has window function calls.
    pub has_window_funcs: bool,
    /// The windows they use (and those of the WINDOW clause).
    pub window_clause: Vec<WindowClause>,
    /// INSERT ... ON CONFLICT.
    pub on_conflict: Option<Box<OnConflictExpr>>,
    /// MERGE's WHEN clauses, in order.
    pub merge_action_list: Vec<MergeAction>,
    /// MERGE's ON condition (the planner makes it the join's).
    pub merge_join_condition: Option<Expr>,
    /// MERGE into a view with INSTEAD OF triggers: the range table entry
    /// the join reads (the expanded view); `result_relation` is then an
    /// unexpanded copy of the view's entry. 0: `result_relation`.
    pub merge_target_relation: usize,
    /// 1-based indexes of the LATERAL range table entries (read from a
    /// stored tree, for the deparser; analysis doesn't track it yet).
    pub lateral: Vec<usize>,
    /// Constraints the query's validity rests on (`constraintDeps`: the
    /// primary keys that make ungrouped columns allowed).
    pub constraint_deps: Vec<Oid>,
    /// The views' WITH CHECK OPTIONs an INSERT/UPDATE through them must
    /// keep, innermost first, after the row-level security checks
    /// (`withCheckOptions`; made by the rewriter).
    pub with_check_options: Vec<WithCheckOption>,
    /// Row-level security was considered: a plan depends on the user and
    /// `row_security` (`hasRowSecurity`; set by the rewriter).
    pub has_row_security: bool,
    /// The result relation's `checkAsUser` (0: the current user): the
    /// owner of the view an INSERT/UPDATE/DELETE went through, unless it is
    /// `security_invoker`. Set by the rewriter.
    pub result_check_as: Oid,
    /// The statement reads the result relation's columns (its
    /// `requiredPerms` has `ACL_SELECT`), noted by the rewriter before a
    /// view target is replaced by its base relation.
    pub result_select: Option<bool>,
    /// What the relations row-level security policies read need, checked
    /// as the policies' table's `checkAsUser` (the rewriter's).
    pub rls_perms: Vec<crate::aclchk::RelPerm>,
    /// The relations SELECT ... FOR UPDATE/SHARE locks (their
    /// `requiredPerms` has `ACL_SELECT_FOR_UPDATE`), by range table index.
    pub locked: Vec<usize>,
    /// The strength a view's locking was pushed down with (`markQueryForLocking`).
    pub pushed_lock: Option<parser::ast::LockClauseStrength>,
    /// The planner's `root->rowMarks` is not empty: a LockRows node even
    /// when only subqueries were marked (their rows are copied for
    /// EvalPlanQual). Planner only.
    pub row_locking: bool,
    /// `rowMarks`: what SELECT ... FOR UPDATE/SHARE locks of the relations
    /// in this query's own FROM.
    pub row_marks: Vec<RowMark>,
    /// The PlaceHolderVars of pulled-up subqueries (planner only).
    pub placeholders: Vec<PlaceHolder>,
    /// The LATERAL references (Vars of the level above) of unused outputs
    /// the planner nulled (planner only): still the subquery's
    /// `lateral_relids` and Memoize keys, which stock computes first.
    pub nulled_lateral: Vec<Var>,
    /// A rule action that is a utility statement (`CMD_UTILITY`, `utilityStmt`;
    /// only NOTIFY can be one). `command_type` is `Select` then, with
    /// nothing else set.
    pub utility: Option<Box<parser::ast::NotifyStmt>>,
}

/// `PlaceHolderVar` + `PlaceHolderInfo`: `expr` read above where it is
/// evaluated as the Var `(rti, attno)` (`attno` >= [`PHV_ATTNO`]), so outer
/// joins above null it. With `eval_at` empty it is computed at the scan of
/// table `rti`; else `rti` is a range table entry no scan reads (a join's,
/// a pulled-up subquery's) and `eval_at` the relations of the join that
/// computes it: their syntactic scope (`phrels`) until the planner
/// narrows it to `ph_eval_at`.
#[derive(Clone, Debug, PartialEq)]
pub struct PlaceHolder {
    pub rti: usize,
    pub attno: i16,
    pub expr: Expr,
    pub eval_at: std::collections::BTreeSet<usize>,
}

/// The first attnum of [`PlaceHolder`] columns.
pub const PHV_ATTNO: i16 = 10000;

impl Query {
    /// `CommandIsReadOnly` is false: the command's tag when a read-only
    /// (non-volatile function) context can't run it.
    pub fn not_read_only(&self) -> Option<&'static str> {
        use parser::ast::LockClauseStrength::*;
        match self.command_type {
            CmdType::Select => self.row_marks.first().map(|m| match m.strength {
                ForKeyShare => "SELECT FOR KEY SHARE",
                ForShare => "SELECT FOR SHARE",
                ForNoKeyUpdate => "SELECT FOR NO KEY UPDATE",
                _ => "SELECT FOR UPDATE",
            }),
            CmdType::Insert => Some("INSERT"),
            CmdType::Update => Some("UPDATE"),
            CmdType::Merge => Some("MERGE"),
            _ => Some("DELETE"),
        }
    }
}

/// `RowMarkClause`: rows of range table entry `rti` get locked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowMark {
    pub rti: usize,
    pub strength: parser::ast::LockClauseStrength,
    pub wait: parser::ast::LockWaitPolicy,
    /// `pushedDown`: from a FOR UPDATE of the enclosing query (not printed
    /// back by ruleutils).
    pub pushed: bool,
}

/// A LockRows plan's row mark (`PlanRowMark` + `ExecAuxRowMark`): the
/// ctid of the row to lock is input column `col`; for an inheritance
/// parent (`isParent`) the member it came from is input column `tableoid`.
#[derive(Clone, Debug, PartialEq)]
pub struct LockMark {
    pub relid: Oid,
    /// The range table entry locked (EvalPlanQual's test tuple goes there).
    pub rti: usize,
    pub col: usize,
    pub tableoid: Option<usize>,
    pub strength: parser::ast::LockClauseStrength,
    pub wait: parser::ast::LockWaitPolicy,
}

/// `WithCheckOption`: a new row (or for some kinds the existing one) must
/// satisfy `qual` (over the result relation; `None`: a CASCADED option on
/// a view without a WHERE clause).
#[derive(Clone, Debug, PartialEq)]
pub struct WithCheckOption {
    pub kind: WcoKind,
    /// The view or table.
    pub relname: String,
    /// A restrictive row-level security policy's name.
    pub polname: Option<String>,
    pub qual: Option<Expr>,
    pub cascaded: bool,
}

/// `WCOKind`: when a [`WithCheckOption`] is checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WcoKind {
    /// A view's WITH CHECK OPTION on the written row.
    ViewCheck,
    /// RLS WITH CHECK of INSERT / UPDATE on the new row.
    RlsInsertCheck,
    RlsUpdateCheck,
    /// RLS USING of ON CONFLICT DO SELECT/UPDATE on the existing row.
    RlsConflictCheck,
    /// RLS USING of MERGE's UPDATE / DELETE actions on the target row.
    RlsMergeUpdateCheck,
    RlsMergeDeleteCheck,
    /// ON CONFLICT DO SELECT/UPDATE's existing row must be visible through
    /// each view the INSERT went through.
    ViewConflictCheck,
}

/// One WHEN clause of MERGE (`MergeAction`). `target_list`: UPDATE's
/// new values, or INSERT's whole new row (defaults filled in), by `resno`
/// (the target's attnum).
#[derive(Clone, Debug, PartialEq)]
pub struct MergeAction {
    pub match_kind: parser::ast::MergeMatchKind,
    /// Insert, Update, Delete or Nothing.
    pub command: parser::ast::CmdType,
    pub override_: parser::ast::OverridingKind,
    pub qual: Option<Expr>,
    pub target_list: Vec<TargetEntry>,
}

/// `OnConflictAction` (DO SELECT isn't supported).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnConflictKind {
    Nothing,
    Update,
    Select,
}

/// One element of an ON CONFLICT inference clause (`InferenceElem`).
#[derive(Clone, Debug, PartialEq)]
pub struct InferenceElem {
    pub expr: Expr,
    pub infercollid: Oid,
    pub inferopclass: Oid,
}

/// `OnConflictExpr`. The `excluded` row's columns are Vars of
/// `excl_rel_index`; SET and WHERE also read the target (`result_relation`).
#[derive(Clone, Debug, PartialEq)]
pub struct OnConflictExpr {
    pub action: OnConflictKind,
    pub arbiter_elems: Vec<InferenceElem>,
    pub arbiter_where: Option<Expr>,
    /// ON CONSTRAINT: the constraint's OID, else 0.
    pub constraint: Oid,
    /// DO UPDATE SET: `(attnum, new value)`.
    pub set: Vec<(i16, Expr)>,
    pub where_clause: Option<Expr>,
    pub excl_rel_index: usize,
    /// DO SELECT's row lock: 0 none, 1 FOR KEY SHARE, 2 FOR SHARE, 3 FOR
    /// NO KEY UPDATE, 4 FOR UPDATE. (Nothing is locked: no lock manager.)
    pub lock_strength: u8,
}

/// The ON CONFLICT of a ModifyTable plan.
#[derive(Clone, Debug, PartialEq)]
pub struct OnConflictPlan {
    pub action: OnConflictKind,
    /// The unique indexes that arbitrate; none: every unique index
    /// (DO NOTHING without an inference clause).
    pub arbiters: Vec<Oid>,
    pub excl_rel_index: usize,
    pub set: Vec<(i16, Expr)>,
    pub where_clause: Option<Expr>,
    pub lock_strength: u8,
}

impl Query {
    /// MERGE's target in the join (see `merge_target_relation`).
    pub fn merge_target(&self) -> usize {
        match self.merge_target_relation {
            0 => self.result_relation,
            n => n,
        }
    }

    pub fn rte(&self, rti: usize) -> &RangeTblEntry {
        &self.rtable[rti - 1]
    }

    /// The table of range table entry `rti` (0 if not a relation).
    pub fn rte_relid(&self, rti: usize) -> storage::Oid {
        match self.rte(rti).kind {
            RteKind::Relation { relid, .. } => relid,
            _ => 0,
        }
    }

    /// This query's own expressions, not those of queries nested in its
    /// range table or WITH list (`query_tree_walker`'s expression part).
    pub fn exprs(&self) -> ExprList<&Expr> {
        let mut out = ExprList::default();
        self.visit_exprs(&mut out);
        out
    }

    /// [`exprs`](Self::exprs) one by one, without making the list.
    pub fn for_each_expr<'a>(&'a self, f: impl FnMut(&'a Expr)) {
        self.visit_exprs(&mut Each(f));
    }

    /// [`exprs_mut`](Self::exprs_mut) one by one, without making the list.
    pub fn for_each_expr_mut<'a>(&'a mut self, f: impl FnMut(&'a mut Expr)) {
        self.visit_exprs_mut(&mut Each(f));
    }

    fn visit_exprs<'a, O: Extend<&'a Expr>>(&'a self, out: &mut O) {
        fn join<'a, O: Extend<&'a Expr>>(n: &'a JoinNode, out: &mut O) {
            if let JoinNode::Join(j) = n {
                join(&j.larg, out);
                join(&j.rarg, out);
                out.extend(&j.quals);
            }
        }
        // (subquery_planner's preprocess_expression order, which numbers
        // the SubPlans)
        out.extend(self.target_list.iter().map(|t| &t.expr));
        out.extend(self.with_check_options.iter().flat_map(|w| &w.qual));
        out.extend(self.returning_list.iter().map(|t| &t.expr));
        for n in &self.jointree.fromlist {
            join(n, out);
        }
        out.extend(&self.jointree.quals);
        for a in &self.merge_action_list {
            out.extend(a.target_list.iter().map(|t| &t.expr));
            out.extend(&a.qual);
        }
        out.extend(&self.merge_join_condition);
        out.extend(&self.having_qual);
        if let Some(oc) = &self.on_conflict {
            out.extend(oc.arbiter_elems.iter().map(|e| &e.expr));
            out.extend(&oc.arbiter_where);
            out.extend(oc.set.iter().map(|s| &s.1));
            out.extend(&oc.where_clause);
        }
        out.extend(&self.limit_offset);
        out.extend(&self.limit_count);
        for w in &self.window_clause {
            out.extend(w.start_offset.iter().chain(&w.end_offset));
        }
        for rte in &self.rtable {
            out.extend(&rte.security_quals);
            out.extend(rte.tablesample.iter().flat_map(|t| t.exprs()));
            match &rte.kind {
                RteKind::Function { functions, .. } => {
                    out.extend(functions.iter().map(|f| &f.funcexpr))
                }
                RteKind::Values { lists, .. } => out.extend(lists.iter().flatten()),
                RteKind::TableFunc(tf) => out.extend(tf.exprs()),
                RteKind::Group { exprs } => out.extend(exprs),
                _ => {}
            }
        }
        out.extend(self.placeholders.iter().map(|p| &p.expr));
    }

    /// [`exprs`](Self::exprs), mutable.
    pub fn exprs_mut(&mut self) -> ExprList<&mut Expr> {
        let mut out = ExprList::default();
        self.visit_exprs_mut(&mut out);
        out
    }

    fn visit_exprs_mut<'a, O: Extend<&'a mut Expr>>(&'a mut self, out: &mut O) {
        fn join<'a, O: Extend<&'a mut Expr>>(n: &'a mut JoinNode, out: &mut O) {
            if let JoinNode::Join(j) = n {
                let j = &mut **j;
                join(&mut j.larg, out);
                join(&mut j.rarg, out);
                out.extend(&mut j.quals);
            }
        }
        out.extend(self.target_list.iter_mut().map(|t| &mut t.expr));
        out.extend(self.with_check_options.iter_mut().flat_map(|w| &mut w.qual));
        out.extend(self.returning_list.iter_mut().map(|t| &mut t.expr));
        for n in &mut self.jointree.fromlist {
            join(n, out);
        }
        out.extend(&mut self.jointree.quals);
        for a in &mut self.merge_action_list {
            out.extend(a.target_list.iter_mut().map(|t| &mut t.expr));
            out.extend(&mut a.qual);
        }
        out.extend(&mut self.merge_join_condition);
        out.extend(&mut self.having_qual);
        if let Some(oc) = &mut self.on_conflict {
            out.extend(oc.arbiter_elems.iter_mut().map(|e| &mut e.expr));
            out.extend(&mut oc.arbiter_where);
            out.extend(oc.set.iter_mut().map(|s| &mut s.1));
            out.extend(&mut oc.where_clause);
        }
        out.extend(&mut self.limit_offset);
        out.extend(&mut self.limit_count);
        for w in &mut self.window_clause {
            out.extend(w.start_offset.iter_mut().chain(&mut w.end_offset));
        }
        for rte in &mut self.rtable {
            out.extend(&mut rte.security_quals);
            out.extend(rte.tablesample.iter_mut().flat_map(|t| t.exprs_mut()));
            match &mut rte.kind {
                RteKind::Function { functions, .. } => {
                    out.extend(functions.iter_mut().map(|f| &mut f.funcexpr))
                }
                RteKind::Values { lists, .. } => out.extend(lists.iter_mut().flatten()),
                RteKind::TableFunc(tf) => out.extend(tf.exprs_mut()),
                RteKind::Group { exprs } => out.extend(exprs),
                _ => {}
            }
        }
        out.extend(self.placeholders.iter_mut().map(|p| &mut p.expr));
    }
}

/// A closure as an [`Extend`] sink ([`Query::for_each_expr`]).
struct Each<F>(F);

impl<T, F: FnMut(T)> Extend<T> for Each<F> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, it: I) {
        it.into_iter().for_each(&mut self.0);
    }
}

/// [`Query::exprs`]' list: the first few in place, no allocation for a
/// simple statement's (P5-36c: one per call was 2% of planning).
pub struct ExprList<T> {
    head: [Option<T>; 12],
    len: usize,
    rest: Vec<T>,
}

impl<T> Default for ExprList<T> {
    fn default() -> Self {
        ExprList {
            head: Default::default(),
            len: 0,
            rest: Vec::new(),
        }
    }
}

impl<T> ExprList<T> {
    fn push(&mut self, e: T) {
        match self.head.get_mut(self.len) {
            Some(slot) => {
                *slot = Some(e);
                self.len += 1;
            }
            None => self.rest.push(e),
        }
    }

    /// The list as a `Vec` (for indexing).
    pub fn to_vec(self) -> Vec<T> {
        self.into_iter().collect()
    }
}

impl<T> Extend<T> for ExprList<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, it: I) {
        it.into_iter().for_each(|e| self.push(e));
    }
}

impl<T> IntoIterator for ExprList<T> {
    type Item = T;
    type IntoIter = std::iter::Chain<
        std::iter::Flatten<std::array::IntoIter<Option<T>, 12>>,
        std::vec::IntoIter<T>,
    >;
    fn into_iter(self) -> Self::IntoIter {
        self.head.into_iter().flatten().chain(self.rest)
    }
}

/// Visit `e` and everything under it, sublink subqueries included, with
/// the query depth relative to where `e` is; `f` returns whether to go
/// below the node (`expression_tree_walker` + `query_tree_walker`).
pub fn walk_expr(e: &Expr, depth: u32, f: &mut dyn FnMut(&Expr, u32) -> bool) {
    errors::check_stack_depth_unwind();
    if !f(e, depth) {
        return;
    }
    if let Expr::SubLink(s) = e {
        walk_query(&s.subselect, depth + 1, f);
    }
    e.for_each_child(|c| walk_expr(c, depth, f));
}

/// [`walk_expr`] over every expression of `q` (at `depth`) and of the
/// queries nested in it (deeper).
pub fn walk_query(q: &Query, depth: u32, f: &mut dyn FnMut(&Expr, u32) -> bool) {
    errors::check_stack_depth_unwind();
    q.for_each_expr(|e| walk_expr(e, depth, f));
    for rte in &q.rtable {
        if let RteKind::Subquery(sq) = &rte.kind {
            walk_query(sq, depth + 1, f);
        }
    }
    for c in &q.cte_list {
        walk_query(&c.query, depth + 1, f);
    }
}

/// `IncrementVarSublevelsUp`: add `delta` to the level of every Var,
/// aggregate and CTE reference pointing `min` or more levels out of `e`.
pub fn adjust_levels(e: &mut Expr, delta: i32, min: u32) {
    errors::check_stack_depth_unwind();
    let bump = |l: &mut u32| {
        if *l >= min {
            *l = (*l as i32 + delta) as u32;
        }
    };
    match e {
        Expr::Var(v) => bump(&mut v.varlevelsup),
        Expr::Coalesce(c) if c.syn.0 > 0 => bump(&mut c.syn.2),
        Expr::Func(f) if f.syn.0 > 0 => bump(&mut f.syn.2),
        Expr::Row(r) if r.wholerow.0 > 0 => bump(&mut r.wholerow.2),
        Expr::Aggref(a) => bump(&mut a.agglevelsup),
        Expr::GroupingFunc(g) => bump(&mut g.agglevelsup),
        Expr::Returning(r) => bump(&mut r.retlevelsup),
        Expr::SubLink(s) => adjust_query_levels(&mut s.subselect, delta, min + 1),
        _ => {}
    }
    for c in e.children_mut() {
        adjust_levels(c, delta, min);
    }
}

/// [`adjust_levels`] over a query (whose own level is `min` - 1 deep).
pub fn adjust_query_levels(q: &mut Query, delta: i32, min: u32) {
    for e in q.exprs_mut() {
        adjust_levels(e, delta, min);
    }
    for rte in &mut q.rtable {
        match &mut rte.kind {
            RteKind::Subquery(sq) => adjust_query_levels(sq, delta, min + 1),
            RteKind::Cte { levelsup, .. } if *levelsup >= min => {
                *levelsup = (*levelsup as i32 + delta) as u32
            }
            _ => {}
        }
    }
    for c in &mut q.cte_list {
        adjust_query_levels(&mut c.query, delta, min + 1);
    }
}

impl Query {
    /// The GROUP range table entry's rtindex and grouping expressions.
    pub fn group_rte(&self) -> Option<(usize, &[Expr])> {
        self.rtable
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, r)| match &r.kind {
                RteKind::Group { exprs } => Some((i + 1, &exprs[..])),
                _ => None,
            })
    }

    /// `flatten_group_exprs`: the GROUP entry's Vars in the target list
    /// and HAVING (sublink subqueries included) become the grouping
    /// expressions they stand for.
    pub fn flatten_group_vars(&mut self) {
        let Some((rti, exprs)) = self.group_rte() else {
            return;
        };
        let exprs = exprs.to_vec();
        for t in &mut self.target_list {
            flatten_group(&mut t.expr, 0, rti, &exprs);
        }
        if let Some(h) = &mut self.having_qual {
            flatten_group(h, 0, rti, &exprs);
        }
    }

    /// `flatten_group_exprs` of one expression of this query.
    pub fn flatten_group_expr(&self, e: &mut Expr) {
        if let Some((rti, exprs)) = self.group_rte() {
            flatten_group(e, 0, rti, exprs);
        }
    }
}

// matches src/backend/optimizer/util/var.c flatten_group_exprs_mutator
fn flatten_group(e: &mut Expr, depth: u32, rti: usize, exprs: &[Expr]) {
    errors::check_stack_depth_unwind();
    fn query(q: &mut Query, depth: u32, rti: usize, exprs: &[Expr]) {
        for e in q.exprs_mut() {
            flatten_group(e, depth, rti, exprs);
        }
        for rte in &mut q.rtable {
            if let RteKind::Subquery(sq) = &mut rte.kind {
                query(sq, depth + 1, rti, exprs);
            }
        }
        for c in &mut q.cte_list {
            query(&mut c.query, depth + 1, rti, exprs);
        }
    }
    match e {
        Expr::Var(v) if v.varlevelsup == depth && v.varno == rti && v.varattno > 0 => {
            let mut n = exprs[v.varattno as usize - 1].clone();
            if depth > 0 {
                adjust_levels(&mut n, depth as i32, 0);
            }
            *e = n;
            return;
        }
        // Only an aggregate's direct arguments are per group.
        Expr::Aggref(a) if a.agglevelsup == depth => {
            for d in &mut a.aggdirectargs {
                flatten_group(d, depth, rti, exprs);
            }
            return;
        }
        Expr::Aggref(a) if a.agglevelsup > depth => return,
        Expr::GroupingFunc(g) if g.agglevelsup >= depth => return,
        Expr::SubLink(s) => query(&mut s.subselect, depth + 1, rti, exprs),
        _ => {}
    }
    for c in e.children_mut() {
        flatten_group(c, depth, rti, exprs);
    }
}

/// One ORDER BY key of a [`Plan::Sort`]: a column of the input, compared
/// with a btree comparison function (`BTORDER_PROC`).
#[derive(Clone, Debug, PartialEq)]
pub struct SortKey {
    pub col: usize,
    pub cmp_proc: Oid,
    /// The btree opfamily and input type `cmp_proc` was looked up in, if
    /// recorded: with no such function (`cmp_proc` 0) the sort fails like
    /// FinishSortSupportFunction.
    pub opfamily: Option<(Oid, Oid)>,
    pub reverse: bool,
    pub nulls_first: bool,
    /// The collation of the key's expression; `Some(0)` if the parser found
    /// none (a collatable type then fails when compared); `None` if the
    /// planner did not record it.
    pub collation: Option<Oid>,
}

/// Hashed grouping of a [`Plan::Agg`] (nodeAgg.c `AGG_HASHED`).
#[derive(Clone, Debug, PartialEq)]
pub struct AggHash {
    /// Per group key: its hash function and equality function.
    pub procs: Vec<(Oid, Oid)>,
    /// The initial hash table size (`build_hash_tables`' nbuckets).
    pub nbuckets: u32,
    /// `hash_planned_partitions` (EXPLAIN's "Planned Partitions").
    pub partitions: i32,
    /// The planner's group estimate (`Agg.numGroups`) and
    /// `hash_agg_entry_size` (0: none), for the executor's limits.
    pub groups: f64,
    pub entry: usize,
}

/// The grouping sets of a [`Plan::Agg`] (`Agg.groupingSets` + `chain`):
/// one rollup per phase, in EXPLAIN order.
#[derive(Clone, Debug, PartialEq)]
pub struct AggSets {
    pub rollups: Vec<AggRollup>,
}

/// One rollup: grouping sets that are prefixes of `keys` (sorted ones:
/// the first sorted rollup reads the sorted input, the next ones sort
/// it again), or one hashed set.
#[derive(Clone, Debug, PartialEq)]
pub struct AggRollup {
    /// The group key columns of the input, in this rollup's order.
    pub keys: Vec<SortKey>,
    /// Each set's number of leading `keys`, largest first.
    pub lens: Vec<usize>,
    pub hashed: Option<AggHash>,
    /// Sorts its input again (EXPLAIN's Sort Key).
    pub sort: bool,
    pub num_groups: f64,
}

impl AggSets {
    /// `AGG_HASHED` / `AGG_MIXED` / `AGG_SORTED` / `AGG_PLAIN` of the top node.
    pub fn strategy(&self) -> &'static str {
        let r = &self.rollups;
        match (r[0].hashed.is_some(), r.len()) {
            (true, n) if r[1..n].iter().all(|x| x.hashed.is_some()) => "Hashed",
            (true, _) => "Mixed",
            _ if r[0].lens[0] == 0 => "Plain",
            _ => "Sorted",
        }
    }
}

/// `varno` of the columns an [`Plan::Agg`] computes: its group keys
/// (attno 1..) and then its aggregates (setrefs.c's `OUTER_VAR` role).
pub const AGG_VARNO: usize = usize::MAX;

/// `varno` of a variable-free grouping-set key's PlaceHolderVar
/// (var.c `mark_nullable_by_grouping`): an input column of the
/// [`Plan::Agg`] (attno: the key's position among the group keys).
pub const GSET_PHV_VARNO: usize = usize::MAX / 2 - 4;

/// How a [`Plan::Agg`] splits aggregation (nodes.h `AggSplit`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AggSplit {
    #[default]
    Simple,
    /// `AGGSPLIT_INITIAL_SERIAL`: under a Gather, one row per group and
    /// worker ("Partial Aggregate").
    Initial,
    /// `AGGSPLIT_FINAL_DESERIAL`: combines the partial rows of each group
    /// ("Finalize Aggregate"); its aggregates' argument is the partial
    /// aggregate's column.
    Final,
}

/// `varno` of a Partial [`Plan::Agg`]'s aggregate columns (attno 1..),
/// which the Finalize Agg above it combines.
pub const PARTIAL_VARNO: usize = usize::MAX / 2 - 2;

/// `varno` of the set-returning function results of the first (lowest)
/// [`Plan::ProjectSet`]; the next one up uses one less, and so on.
pub const PROJSET_VARNO: usize = usize::MAX - 1;

/// `varno` of the window PARTITION BY / ORDER BY values, computed once
/// below the first [`Plan::WindowAgg`] (attno 1..).
pub const WINKEY_VARNO: usize = usize::MAX / 2 + 1;

/// `varno` of window function results: `(WINDOW_VARNO, n)` is the n-th
/// distinct window function call of the query.
pub const WINDOW_VARNO: usize = usize::MAX / 2 + 2;

/// `varno` of a [`Plan::Result`]'s output columns (attno 1..), as the
/// nodes above it read them through Sort / Unique / Limit (setrefs.c's
/// `OUTER_VAR`): the final projection over a sort-input target
/// (`make_sort_input_target`).
pub const RESULT_VARNO: usize = usize::MAX / 2 - 1;

/// `varno` of the columns of a [`Plan::ForeignRel`] of an upper relation
/// (attno 1..): its `tlist` entries (setrefs.c's `INDEX_VAR` into
/// `fdw_scan_tlist`).
pub const FDW_VARNO: usize = usize::MAX / 2 - 3;

/// A plan tree (plannodes.h). Scans and joins output rows laid out as the
/// concatenation of their range table entries' needed columns
/// ([`Plan::layout`]); `Result` and everything above it output the target
/// list in order, junk columns included.
#[derive(Clone, Debug, PartialEq)]
pub enum Plan {
    /// Projection (and filter) over `child`, or over one empty row.
    Result {
        tlist: Vec<Expr>,
        qual: Vec<Expr>,
        child: Option<Box<Plan>>,
    },
    /// A join that computes PlaceHolderVars (placeholder.c
    /// `add_placeholders_to_joinrel`: stock evaluates them in the join's
    /// target list): `tlist` over `child`, returned labeled `layout`.
    /// EXPLAIN shows it as `child` with `tlist` as its output.
    Project {
        tlist: Vec<Expr>,
        layout: Vec<(usize, i16)>,
        child: Box<Plan>,
    },
    SeqScan {
        scanrelid: usize,
        relid: Oid,
        /// The attnums we read, in output order (system columns too).
        cols: Vec<i16>,
        /// How many of `cols`, at the end, only `qual` reads (not needed
        /// above the scan): the executor deforms them for the quals and
        /// returns them NULL (no value carried up through joins).
        qual_only: usize,
        qual: Vec<Expr>,
        /// `TABLESAMPLE`: a Sample Scan (nodeSamplescan.c).
        sample: Option<Box<TableSampleClause>>,
        /// A foreign table's: a Foreign Scan (nodeForeignscan.c).
        fdw: Option<Box<ForeignScan>>,
        /// A Parallel Seq Scan (a partial path's): the workers it was
        /// costed for; 0 if not parallel.
        parallel: u32,
    },
    /// A Foreign Scan of a join or upper relation (`scanrelid` 0: the
    /// wrapper does the join, grouping, sort or limit remotely): rows laid
    /// out as `layout` that pass `qual`. `relid` is one of its foreign
    /// tables (the wrapper's routine), `relids` the relations it reads
    /// (`fs_base_relids`). An upper relation's (grouping) rows are its
    /// `tlist` (`fdw_scan_tlist`, over the base relations' columns), laid
    /// out as `(FDW_VARNO, 1..)`.
    ForeignRel {
        relid: Oid,
        relids: Vec<usize>,
        layout: Vec<(usize, i16)>,
        tlist: Vec<Expr>,
        qual: Vec<Expr>,
        fdw: Box<ForeignScan>,
        /// The wrapper's estimates: startup and total cost, rows.
        cost: (f64, f64, f64),
        /// A join's local join plan for EvalPlanQual rechecks (its
        /// `fdw_outerpath`'s plan, `outerPlan`).
        outer: Option<Box<Plan>>,
    },
    /// A btree index scan (nodeIndexscan.c, nodeIndexonlyscan.c): the
    /// rows of `relid` whose `indexid` entries satisfy `indexqual`, in
    /// index order (reversed if `backward`), that pass `qual`. Output as
    /// [`Plan::SeqScan`]. An index-only scan (btree) takes rows on
    /// all-visible heap pages from the index tuples.
    IndexScan {
        scanrelid: usize,
        relid: Oid,
        cols: Vec<i16>,
        qual: Vec<Expr>,
        index: Box<IndexScanSpec>,
        backward: bool,
        index_only: bool,
        cost: ScanCost,
    },
    /// The rows of `relid` at the TIDs `bitmap` gives (a tree of
    /// `BitmapIndexScan`, `BitmapAnd`, `BitmapOr`), in physical order,
    /// that pass `recheck` and `qual` (nodeBitmapHeapscan.c).
    BitmapHeapScan {
        scanrelid: usize,
        relid: Oid,
        cols: Vec<i16>,
        qual: Vec<Expr>,
        recheck: Vec<Expr>,
        bitmap: Box<Plan>,
        cost: ScanCost,
    },
    /// The rows of `relid` at the TIDs `tidcond` gives (nodeTidscan.c: an
    /// OR of `ctid = X` and `ctid = ANY (array)`), or, with `range`, in the
    /// TID range its AND of `ctid < X` etc. says (nodeTidrangescan.c); a
    /// lone qual stands for itself. `qual` is the rest. Output as
    /// [`Plan::SeqScan`].
    TidScan {
        scanrelid: usize,
        relid: Oid,
        cols: Vec<i16>,
        qual: Vec<Expr>,
        tidcond: Expr,
        range: bool,
        /// A parallel (partial) TID range scan's workers; 0: not parallel.
        parallel: u32,
        cost: ScanCost,
    },
    /// The TIDs of `index` entries matching its quals (nodeBitmapIndexscan.c).
    BitmapIndexScan {
        scanrelid: usize,
        index: Box<IndexScanSpec>,
        cost: ScanCost,
    },
    BitmapAnd {
        children: Vec<Plan>,
        cost: ScanCost,
    },
    BitmapOr {
        children: Vec<Plan>,
        cost: ScanCost,
    },
    ValuesScan {
        scanrelid: usize,
        lists: Vec<Vec<Expr>>,
        qual: Vec<Expr>,
    },
    /// A subquery's non-junk output columns as range table entry `scanrelid`.
    SubqueryScan {
        scanrelid: usize,
        ncols: usize,
        child: Box<Plan>,
        qual: Vec<Expr>,
        /// `child`'s query level (`Planned::levels`); `None`: this one's
        /// (a set operation's inner node).
        level: Option<usize>,
        /// Not `trivial_subqueryscan`: stock's would return other columns
        /// than the subquery's own (junk columns, or the projection above
        /// returns others), so EXPLAIN shows it even without quals.
        projects: bool,
        /// Its whole row is read above (a `ROW_MARK_COPY` mark): stock's
        /// scan returns it, so never trivial (createplan.c
        /// use_physical_tlist refuses whole-row Vars).
        wholerow: bool,
    },
    /// With `params` (a LATERAL inner side), each outer row sets them
    /// (expressions over the outer row) and the inner side runs again.
    NestLoop {
        jointype: JoinType,
        outer: Box<Plan>,
        inner: Box<Plan>,
        joinqual: Vec<Expr>,
        qual: Vec<Expr>,
        params: Vec<(usize, Expr)>,
        /// The planner's rows and width: its join relation's (or
        /// parameterized path's rows), all workers' rows for a partial
        /// join (the path's `rows` before the parallel divisor;
        /// createplan.c copy_generic_path_info). EXPLAIN recomputes them
        /// from the inputs without it.
        size: Option<(f64, i32)>,
        /// `inner_unique`: each outer row has at most one inner match
        /// (`innerrel_is_unique`); the join's `SemiAntiJoinFactors` as the
        /// planner computed them from all its clauses.
        inner_unique: Option<(f64, f64)>,
    },
    /// A hash join (nodeHashjoin.c): `inner` is a [`Plan::Hash`] of the
    /// rows to hash on the inner sides of `hashclauses` (each
    /// `outer_expr = inner_expr` by an operator with hash support); each
    /// outer row probes it. `joinqual` and `qual` as for
    /// [`Plan::NestLoop`] (the hash clauses are join quals too).
    HashJoin {
        jointype: JoinType,
        outer: Box<Plan>,
        inner: Box<Plan>,
        hashclauses: Vec<Expr>,
        joinqual: Vec<Expr>,
        qual: Vec<Expr>,
        /// As for [`Plan::NestLoop`].
        size: Option<(f64, i32)>,
        /// As for [`Plan::NestLoop`].
        inner_unique: Option<(f64, f64)>,
    },
    /// A merge join (nodeMergejoin.c): `outer` and `inner` come sorted on
    /// the keys of `mergeclauses` (each `outer_expr = inner_expr` by a
    /// btree equality), each clause's key in the order of `strategies`
    /// (btree opfamily, reverse, nulls first). `joinqual` and `qual` as
    /// for [`Plan::NestLoop`] (the merge clauses are join quals too).
    MergeJoin {
        jointype: JoinType,
        outer: Box<Plan>,
        inner: Box<Plan>,
        mergeclauses: Vec<Expr>,
        strategies: Vec<(Oid, bool, bool)>,
        joinqual: Vec<Expr>,
        qual: Vec<Expr>,
        /// As for [`Plan::NestLoop`].
        size: Option<(f64, i32)>,
        /// As for [`Plan::NestLoop`].
        inner_unique: Option<(f64, f64)>,
    },
    /// The inner side of a [`Plan::HashJoin`] (nodeHash.c); `parallel`:
    /// a Parallel Hash (a shared table built from a partial `child`).
    /// `rows` and `width`: the planner's estimate of the table (all
    /// workers' rows for a Parallel Hash, `rows_total`); `workers`: a
    /// Parallel Hash's other participants. The executor sizes its table
    /// with them (`ExecHashTableCreate`). `skew`: the table column the
    /// outer key is (`skewTable`, `skewColumn`, `skewInherit`), whose most
    /// common values get skew buckets.
    Hash {
        child: Box<Plan>,
        parallel: bool,
        rows: f64,
        width: i32,
        workers: u32,
        skew: Option<(Oid, i16, bool)>,
        /// The columns of `child`'s rows the table keeps, in stock's order
        /// (its target list: what the join above reads, `build_path_tlist`
        /// of the inner relation's reltarget); `None`: all of them.
        cols: Option<Vec<(usize, i16)>>,
    },
    /// `child`'s rows, kept for rescans (nodeMaterial.c). A nested loop
    /// reads its inner side once anyway and a merge join keeps the rows
    /// back to its mark, so this only shows in EXPLAIN. `for_merge`: a
    /// merge join's inner side (costed as create_mergejoin_plan labels it).
    Material {
        child: Box<Plan>,
        for_merge: bool,
    },
    /// A cache of a parameterized nested loop inner side's rows by the
    /// values of `keys` (outer-side expressions; nodeMemoize.c), filled
    /// and read by the [`Plan::NestLoop`] above it. `binary`: keys compare
    /// bytewise. The planner's estimates (for EXPLAIN): `calls` lookups,
    /// `ndistinct` keys, `entries` capacity, `hit_ratio`.
    Memoize {
        child: Box<Plan>,
        keys: Vec<Expr>,
        binary: bool,
        calls: f64,
        ndistinct: f64,
        entries: u32,
        hit_ratio: f64,
        /// `hash_mem` (bytes) when planned: the cache's memory limit.
        mem_limit: u64,
    },
    /// Rows of `child` (sorted on `keys`) that differ from the previous
    /// one on `keys` (nodeUnique.c).
    Unique {
        keys: Vec<SortKey>,
        child: Box<Plan>,
    },
    /// The children's rows, one child after another (nodeAppend.c). An
    /// inheritance parent's scan (`apprelid` > 0): each child scans one
    /// member table, translated to the parent's columns `cols`. With
    /// `merge` keys a Merge Append (nodeMergeAppend.c): each child sorted
    /// on them, merged into one sorted stream. `ordered`: a plain Append
    /// whose children already come in the wanted order (costed like
    /// cost_append's ordered case). `parallel`: a partial Append's
    /// workers (0: not partial); `aware`: a parallel-aware one ("Parallel
    /// Append") with its first partial child (`first_partial_path`; the
    /// children before it are non-partial). A partitionwise join's
    /// (`apprelid` 0, each child a [`Plan::Project`] to the parent join's
    /// columns): `cols` are the join's relations (`apprelids`). `relid`:
    /// the inheritance parent's table (0 if none). `exprs`: a Merge
    /// Append's computed sort keys (over the parent's columns), which each
    /// child returns after `cols` (prepare_sort_from_pathkeys's resjunk
    /// columns); not in the layout.
    Append {
        children: Vec<Plan>,
        apprelid: usize,
        relid: storage::Oid,
        cols: Vec<i16>,
        prune: Vec<AppendPrune>,
        merge: Vec<SortKey>,
        exprs: Vec<Expr>,
        ordered: bool,
        parallel: u32,
        aware: Option<usize>,
    },
    /// A scan or join proven empty by a constant FALSE qual (a dummy rel;
    /// stock's Result of `RESULT_TYPE_SCAN` / `RESULT_TYPE_JOIN`): returns
    /// no rows. `layout` is what the replaced plan returned, `relids` the
    /// relations it read (EXPLAIN's "Replaces:").
    Dummy {
        layout: Vec<(usize, i16)>,
        relids: Vec<usize>,
        /// A set operation's (`RESULT_TYPE_UPPER`: "Replaces: Aggregate").
        upper: bool,
    },
    /// INTERSECT / EXCEPT [ALL] of two inputs over all their columns
    /// (nodeSetOp.c): sorted inputs, or with `hashed` (`partitions`
    /// unused) the left input in a hash table, its groups out in stock's
    /// table order.
    SetOp {
        op: SetOpKind,
        all: bool,
        keys: Vec<SortKey>,
        hashed: Option<AggHash>,
        left: Box<Plan>,
        right: Box<Plan>,
    },
    /// The rows of WITH query `cte` (computed once, shared by all scans).
    CteScan {
        scanrelid: usize,
        cte: usize,
        ncols: usize,
        qual: Vec<Expr>,
    },
    /// The working table of [`Plan::RecursiveUnion`] `wt`.
    WorkTableScan {
        scanrelid: usize,
        wt: usize,
        ncols: usize,
        /// (type, typmod) of each column, for the width estimate
        coltypes: Vec<(Oid, i32)>,
        /// Estimated rows (10 x the non-recursive term's)
        rows: f64,
        qual: Vec<Expr>,
    },
    /// `nonrec`, then `rec` over and over with the previous round's rows as
    /// working table `wt`, until a round adds none. `distinct` (UNION):
    /// the column types to drop duplicate rows by.
    RecursiveUnion {
        wt: usize,
        nonrec: Box<Plan>,
        rec: Box<Plan>,
        /// WITH queries planned inside `rec` (their rows reset each round).
        rec_ctes: std::ops::Range<usize>,
        distinct: Option<Vec<Oid>>,
    },
    /// `child`'s rows sorted on `keys`: columns of the rows, then of
    /// `exprs` (computed per row over them for the sort only, like
    /// resjunk sort columns).
    Sort {
        keys: Vec<SortKey>,
        exprs: Vec<Expr>,
        /// Nonzero: an Incremental Sort (nodeIncrementalSort.c), its input
        /// already sorted on this many leading `keys`.
        presorted: usize,
        child: Box<Plan>,
    },
    Limit {
        offset: Option<Expr>,
        count: Option<Expr>,
        /// WITH TIES: the ORDER BY columns whose equal values keep rows
        /// coming after the count is reached (`uniqColIdx`); empty if not.
        ties: Vec<SortKey>,
        child: Box<Plan>,
    },
    /// `LockRows` (nodeLockRows.c): lock each row's `marks`, dropping rows
    /// deleted meanwhile or (SKIP LOCKED) locked.
    LockRows {
        marks: Vec<LockMark>,
        /// The other relations' marks EvalPlanQual reuses: (range table
        /// index, column, copy): the whole row of one that isn't a table
        /// (`ROW_MARK_COPY`), else an unlocked table's ctid
        /// (`ROW_MARK_REFERENCE`).
        copies: Vec<(usize, usize, bool)>,
        child: Box<Plan>,
    },
    /// Aggregation (`Agg`, nodeAgg.c). The child's rows are the group key
    /// values (`group.len()` of them, sorted on `group` unless plain) and
    /// then the columns the upper level reads. One output row per group (one
    /// row for plain aggregation, even with no input): the group's first
    /// input row (NULLs for plain aggregation over no rows), then each
    /// aggregate's result. `layout` names the output columns: group keys
    /// and aggregates as `(AGG_VARNO, n)`, the others as their Vars.
    /// With `hashed`, the input is unsorted and the groups come out in
    /// stock's hash table order (`AGG_HASHED`). An empty `layout` (hashed
    /// DISTINCT / UNION, no aggregates): the output is the input's
    /// columns, `group` naming the key columns among them.
    Agg {
        group: Vec<SortKey>,
        hashed: Option<AggHash>,
        /// Arguments are over the input row (the first columns of `layout`).
        aggs: Vec<Aggref>,
        /// GROUPING() calls (after the aggregates in the output, as
        /// `(AGG_VARNO, -1 - i)`): the group key columns of their arguments,
        /// with the argument as written where it isn't the group key
        /// expression itself (EXPLAIN shows it: setrefs.c leaves it).
        grouping: Vec<Vec<(usize, Option<Expr>)>>,
        /// Grouping sets: then `group` is every group key (each set's
        /// columns not in it come out NULL) and `hashed` is None.
        sets: Option<Box<AggSets>>,
        layout: Vec<(usize, i16)>,
        /// Partial / Finalize aggregation (`aggsplit`).
        split: AggSplit,
        /// `AGG_SORTED` with no `group` keys (every GROUP BY key was
        /// redundant, planner.c `processed_groupClause`): one group, but no
        /// row at all for no input (unlike plain aggregation).
        grouped: bool,
        /// The query has aggregates (`parse->hasAggs`): with no `aggs` left
        /// (a FROM subquery's unused aggregate outputs became NULLs,
        /// remove_unused_subquery_outputs) it is still an Agg node, not
        /// a Group (create_group_path is for queries without aggregates).
        has_aggs: bool,
        child: Box<Plan>,
    },
    /// The rows of a parallel plan (nodeGather.c; with `merge` keys
    /// nodeGatherMerge.c, `child` sorted on them). `workers` planned;
    /// `single_copy`: one copy of `child` runs (debug_parallel_query);
    /// `invisible`: EXPLAIN hides it (debug_parallel_query = regress).
    /// `exprs`: the computed `merge` keys (over `child`'s columns; keys
    /// past them name these), prepare_sort_from_pathkeys's resjunk
    /// columns: computed per row for the merge, not returned.
    Gather {
        child: Box<Plan>,
        workers: u32,
        single_copy: bool,
        invisible: bool,
        merge: Vec<SortKey>,
        exprs: Vec<Expr>,
        /// The planner's rows (none: EXPLAIN works them out).
        rows: Option<f64>,
    },
    /// The window functions of one window (`WindowAgg`, nodeWindowAgg.c).
    /// The child's rows come sorted on `partition` then `order`; each
    /// output row is the input row (columns named by `layout`) and then
    /// each function's value, as `(WINDOW_VARNO, ids[i])`.
    WindowAgg {
        funcs: Vec<WindowFunc>,
        ids: Vec<i16>,
        partition: Vec<SortKey>,
        order: Vec<SortKey>,
        /// The frame (options, offsets, RANGE support functions).
        clause: Box<WindowClause>,
        layout: Vec<(usize, i16)>,
        /// `runCondition`: once false (over the output row), the rest of
        /// the partition needs no window function values (pass-through) or,
        /// the top window without PARTITION BY, no more rows at all.
        run_condition: Vec<Expr>,
        /// The top window's filter: the lower windows' run conditions.
        qual: Vec<Expr>,
        /// `topWindow`.
        top: bool,
        child: Box<Plan>,
    },
    /// Set-returning functions in the target list (nodeProjectSet.c): per
    /// input row (from `child`, or one empty row) that passes `qual`, the
    /// calls in `srfs` run in lockstep, one output row per step until all
    /// are done (finished ones give NULL). Output: the input row, then each
    /// call's value as `(varno, 1..)`.
    ProjectSet {
        srfs: Vec<Expr>,
        varno: usize,
        qual: Vec<Expr>,
        child: Option<Box<Plan>>,
    },
    /// Functions in FROM (nodeFunctionscan.c): their rows side by side
    /// (`ROWS FROM`, shorter ones padded with NULLs), then the ordinality.
    /// With a `child` (a LATERAL reference: the functions read its
    /// columns), the functions run once per child row and each output row
    /// is the child row followed by the function columns.
    FunctionScan {
        scanrelid: usize,
        functions: Vec<RangeTblFunction>,
        ordinality: bool,
        qual: Vec<Expr>,
        child: Option<Box<Plan>>,
    },
    /// JSON_TABLE (nodeTableFuncscan.c). With a `child` (LATERAL references)
    /// it runs once per child row, like [`Plan::FunctionScan`].
    TableFuncScan {
        scanrelid: usize,
        tf: Box<TableFunc>,
        qual: Vec<Expr>,
        child: Option<Box<Plan>>,
    },
    /// INSERT, UPDATE or DELETE on `relid`, one row per child row. INSERT:
    /// the child row holds the columns `attnums` (others are NULL).
    /// UPDATE: the child row is the new values of the columns `attnums`,
    /// then junk columns where `row` says: the old row's ctid (DELETE:
    /// no new values; both read the old row by it), the other tables'
    /// marks and RETURNING's columns of them. `returning` reads the
    /// written row as range table entry `rti`.
    ModifyTable {
        operation: CmdType,
        relid: Oid,
        rti: usize,
        attnums: Vec<i16>,
        returning: Vec<Expr>,
        /// UPDATE/DELETE: where the child row has its junk columns.
        row: RowLayout,
        /// The marks EvalPlanQual uses: (range table index, position among
        /// the marks, whole row (`ROW_MARK_COPY`) or else a table's ctid
        /// (`ROW_MARK_REFERENCE`)).
        epq_marks: Vec<(usize, usize, bool)>,
        child: Box<Plan>,
        /// UPDATE/DELETE through an inheritance parent: the member tables
        /// (the parent first); the child row has their `tableoid`.
        children: Vec<InhChild>,
        /// INSERT ... ON CONFLICT.
        on_conflict: Option<Box<OnConflictPlan>>,
        /// MERGE (`operation` Merge).
        merge: Option<Box<MergePlan>>,
        /// The views' check options, over the written row as `rti`.
        wcos: Vec<WithCheckOption>,
        /// What OLD and NEW are called in `returning` (EXPLAIN).
        returning_aliases: Box<[Option<String>; 2]>,
        /// The foreign result relations' `fdw_private` (`PlanForeignModify`).
        fdw_modify: Vec<(Oid, Vec<String>)>,
    },
}

/// MERGE in a ModifyTable. Into a view (INSTEAD OF triggers) the child
/// row is the target's columns (NULL when no target row matched), then the
/// Vars `cols` (of the source and target system columns), then
/// `source_present` if there is one, then the view's row marker. Into a
/// table (preptlist.c) it is the target's `ctid` (unless `ctid_first` is
/// false), the Vars `cols`, `source_present`, the row marks, then
/// `tableoid` (inheritance) and the `ctid`; the executor fetches the
/// target's columns by the ctid (ExecMergeMatched).
#[derive(Clone, Debug, PartialEq)]
pub struct MergePlan {
    pub actions: Vec<MergeAction>,
    pub cols: Vec<(usize, i16)>,
    /// Non-NULL exactly when a source row joined (NOT MATCHED BY SOURCE
    /// actions only); `None` with those: the join condition rechecked.
    pub source_present: Option<Expr>,
    pub join_condition: Option<Expr>,
    /// The range table index of the target the actions' Vars read.
    pub target_rti: usize,
    /// A table target that is not an inheritance parent: its ctid comes
    /// first in the child row (add_row_identity_columns before the
    /// actions' Vars), not last.
    pub ctid_first: bool,
}

/// What an index scan reads: the index and its conditions.
#[derive(Clone, Debug, PartialEq)]
pub struct IndexScanSpec {
    pub indexid: Oid,
    /// The index conditions in index column order, each with its 1-based
    /// column: `indexed_expr op value`, `indexed_expr op ANY (array)`, or
    /// a NULL test (`indexqualorig`; the scan keys come from these).
    pub quals: Vec<(usize, Expr)>,
    /// GiST: the ORDER BY operators the index orders by (`indexorderbyorig`:
    /// `indexed_expr op value`), with their columns.
    pub orderbys: Vec<(usize, Expr)>,
}

/// The planner's estimates for a scan node (EXPLAIN shows them).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScanCost {
    pub startup: f64,
    pub total: f64,
    pub rows: f64,
    /// The table's rows (`baserel->rows`: fewer `rows` for a
    /// parameterized scan; 0: `rows`).
    pub rel_rows: f64,
    /// The table's tuple count (`baserel->tuples`).
    pub tuples: f64,
    /// A partial (parallel) scan's workers (0: not partial).
    pub workers: u32,
}

/// Run-time pruning of a partitioned table's Append (`PartitionPruneInfo`):
/// its quals use stable functions or Params, so the executor prunes again
/// when it starts (initial pruning) and, with `PARAM_EXEC` values, at
/// each (re)scan (exec-time pruning). An Append has one per partitioned
/// table it scans (a UNION ALL of several: make_partition_pruneinfo's
/// `prunerelinfos`).
#[derive(Clone, Debug, PartialEq)]
pub struct AppendPrune {
    /// The partitioned table.
    pub relid: Oid,
    /// Its range table entry (the Append's `apprelid` unless it is a
    /// UNION ALL leaf).
    pub rti: usize,
    /// Its scan's quals (over its columns, as Vars of `rti`).
    pub quals: Vec<Expr>,
    /// Per child: the partition it scans (0: not this table's, kept).
    pub parts: Vec<Oid>,
    /// Initial pruning can remove children (some quals have stable
    /// functions or external Params), not only exec-time pruning.
    pub initial: bool,
    /// Some quals compare the key with `PARAM_EXEC` values: the executor
    /// prunes again at each (re)scan (`execparamids`).
    pub exec: bool,
}

/// Where an UPDATE/DELETE child row has its junk columns, read off the
/// final target list by their names (`plan::modify_row_layout`), so the
/// planner's order (preprocess_targetlist, expand_inherited_rtentry) is
/// the one place that decides it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RowLayout {
    /// The target's ctid (a view with INSTEAD OF triggers: its old row,
    /// whole).
    pub rowid: usize,
    /// A foreign table's old row (`wholerow`, for its row triggers).
    pub wholerow: Option<usize>,
    /// An inheritance tree's member's `tableoid`.
    pub tableoid: Option<usize>,
    /// The first of the other relations' marks (`epq_marks` count from it).
    pub marks: usize,
    /// The first of RETURNING's columns of other tables (in a row).
    pub extras: usize,
}

/// A member table of an inheritance parent's scan (an `AppendRelInfo`).
#[derive(Clone, Debug, PartialEq)]
pub struct InhChild {
    /// Its own range table entry.
    pub rti: usize,
    pub relid: Oid,
    /// Per parent attnum (1-based index): the child's attnum, 0 for a
    /// dropped column (`translated_vars`).
    pub attmap: Vec<i16>,
    /// A UNION ALL appendrel member's (`attmap` empty): per parent
    /// column, the expression over the member computing it (the pulled-up
    /// leaf's output, `translated_vars`).
    pub exprs: Vec<Expr>,
}

impl Plan {
    /// A parallel-aware scan's workers (`parallel_workers`); 0: not one.
    pub fn parallel_workers(&self) -> u32 {
        match self {
            Plan::SeqScan { parallel, .. }
            | Plan::TidScan { parallel, .. }
            | Plan::Append { parallel, .. } => *parallel,
            Plan::IndexScan { cost, .. } | Plan::BitmapHeapScan { cost, .. } => cost.workers,
            _ => 0,
        }
    }

    /// `parallel_aware`: a parallel scan, a Parallel Hash or its join.
    pub fn parallel_aware(&self) -> bool {
        match self {
            Plan::Hash { parallel, .. } => *parallel,
            Plan::HashJoin { inner, .. } => inner.parallel_aware(),
            Plan::Append { aware, .. } => aware.is_some(),
            p => p.parallel_workers() > 0,
        }
    }

    /// The `(rtindex, attnum)` of each output column of a scan or join.
    pub fn layout(&self) -> Vec<(usize, i16)> {
        match self {
            Plan::SeqScan {
                scanrelid, cols, ..
            }
            | Plan::IndexScan {
                scanrelid, cols, ..
            }
            | Plan::BitmapHeapScan {
                scanrelid, cols, ..
            }
            | Plan::TidScan {
                scanrelid, cols, ..
            } => cols.iter().map(|&a| (*scanrelid, a)).collect(),
            Plan::ValuesScan {
                scanrelid, lists, ..
            } => (1..=lists[0].len() as i16)
                .map(|a| (*scanrelid, a))
                .collect(),
            Plan::SubqueryScan {
                scanrelid, ncols, ..
            } => (1..=*ncols as i16).map(|a| (*scanrelid, a)).collect(),
            Plan::CteScan {
                scanrelid, ncols, ..
            }
            | Plan::WorkTableScan {
                scanrelid, ncols, ..
            } => (1..=*ncols as i16).map(|a| (*scanrelid, a)).collect(),
            Plan::ForeignRel { layout, .. } => layout.clone(),
            Plan::NestLoop { outer, inner, .. }
            | Plan::HashJoin { outer, inner, .. }
            | Plan::MergeJoin { outer, inner, .. } => {
                let mut l = outer.layout();
                l.extend(inner.layout());
                l
            }
            Plan::Hash { child, .. }
            | Plan::Gather { child, .. }
            | Plan::Material { child, .. }
            | Plan::Memoize { child, .. }
            | Plan::Sort { child, .. } => child.layout(),
            // a hashed DISTINCT returns its input's columns (a semi join's
            // unique-ified RHS: a scan's)
            Plan::Agg {
                layout,
                aggs,
                child,
                ..
            } if layout.is_empty() && aggs.is_empty() => child.layout(),
            Plan::Agg { layout, .. } => layout.clone(),
            Plan::Unique { child, .. } | Plan::LockRows { child, .. } => child.layout(),
            Plan::WindowAgg { layout, ids, .. } => {
                let mut l = layout.clone();
                l.extend(ids.iter().map(|&i| (WINDOW_VARNO, i)));
                l
            }
            Plan::ProjectSet {
                srfs, varno, child, ..
            } => {
                let mut l = child.as_ref().map_or(Vec::new(), |c| c.layout());
                l.extend((1..=srfs.len() as i16).map(|a| (*varno, a)));
                l
            }
            Plan::FunctionScan {
                scanrelid,
                functions,
                ordinality,
                child,
                ..
            } => {
                let mut l = child.as_ref().map_or(Vec::new(), |c| c.layout());
                let n = functions.iter().map(|f| f.colcount).sum::<usize>() + *ordinality as usize;
                l.extend((1..=n as i16).map(|a| (*scanrelid, a)));
                l
            }
            Plan::TableFuncScan {
                scanrelid,
                tf,
                child,
                ..
            } => {
                let mut l = child.as_ref().map_or(Vec::new(), |c| c.layout());
                l.extend((1..=tf.colnames.len() as i16).map(|a| (*scanrelid, a)));
                l
            }
            Plan::Append { apprelid, cols, .. } if *apprelid > 0 => {
                cols.iter().map(|&a| (*apprelid, a)).collect()
            }
            // a partitionwise join's: each child projected to the parent
            // join's columns; a partitionwise grouping's: its children's
            Plan::Append { children, .. } if !children.is_empty() => children[0].layout(),
            Plan::Dummy { layout, .. } | Plan::Project { layout, .. } => layout.clone(),
            Plan::Result { tlist, .. } => (1..=tlist.len() as i16)
                .map(|a| (RESULT_VARNO, a))
                .collect(),
            _ => Vec::new(),
        }
    }
}
