//! The raw parse tree: what `gram.y` builds before parse analysis.
//!
//! Types and fields are named after `src/include/nodes/parsenodes.h` and
//! `primnodes.h` (`A_Expr` → [`AExpr`], `stmt_location` → `stmt_location`).
//! Only fields the grammar sets are here; fields that parse analysis fills
//! (`typeOid`, `casetype`, `argisrow`, `cooked_default`, ...) are left out.
//!
//! Where upstream has a `Node *` that can hold several node types we use an
//! enum: [`Node`] for expressions, [`Stmt`] for statements, [`TableRef`] for
//! FROM items. A NULL pointer is `None`, an empty `List` an empty `Vec`.
//! A list of `String` nodes (qualified names) is a `Vec<String>`.

/// Byte offset into the query text, or -1 if unknown (upstream's `ParseLoc`).
pub type Loc = i32;

/// One statement of a multi-statement string, with its byte span
/// (`stmt_len` 0 means "to the end of the string").
#[derive(Clone, Debug, PartialEq)]
pub struct RawStmt {
    pub stmt: Stmt,
    pub stmt_location: Loc,
    pub stmt_len: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    Select(Box<SelectStmt>),
    Insert(Box<InsertStmt>),
    Update(Box<UpdateStmt>),
    Delete(Box<DeleteStmt>),
    Create(Box<CreateStmt>),
    Drop(DropStmt),
    Transaction(TransactionStmt),
    VariableSet(VariableSetStmt),
    VariableShow(VariableShowStmt),
}

/// An expression node (`Node *` in expression position).
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    AConst(AConst),
    ColumnRef(ColumnRef),
    ParamRef(ParamRef),
    AExpr(Box<AExpr>),
    BoolExpr(BoolExpr),
    TypeCast(Box<TypeCast>),
    CollateClause(Box<CollateClause>),
    FuncCall(Box<FuncCall>),
    NamedArgExpr(Box<NamedArgExpr>),
    AIndirection(Box<AIndirection>),
    AArrayExpr(AArrayExpr),
    SubLink(Box<SubLink>),
    CaseExpr(Box<CaseExpr>),
    NullTest(Box<NullTest>),
    BooleanTest(Box<BooleanTest>),
    RowExpr(RowExpr),
    CoalesceExpr(CoalesceExpr),
    MinMaxExpr(MinMaxExpr),
    SqlValueFunction(SqlValueFunction),
    SetToDefault(SetToDefault),
    /// Only in `VariableSetStmt.args` of `SET TRANSACTION ...`.
    DefElem(Box<DefElem>),
    /// A bare `List` where upstream puts one in a `Node *`: the right side of
    /// `IN (...)` and the two bounds of `BETWEEN`.
    List(Vec<Node>),
}

/// The value of an [`AConst`] (upstream's `ValUnion`).
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Integer(i32),
    /// Numeric literal kept as text (may start with `-` after negation).
    Float(String),
    Boolean(bool),
    String(String),
    /// `b...` or `x...` (the lexer's prefix kept, as upstream).
    BitString(String),
}

/// A literal. `val: None` is SQL NULL (upstream's `isnull`).
#[derive(Clone, Debug, PartialEq)]
pub struct AConst {
    pub val: Option<Value>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ColumnField {
    String(String),
    AStar,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnRef {
    pub fields: Vec<ColumnField>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParamRef {
    pub number: i32,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AExprKind {
    Op,
    OpAny,
    OpAll,
    Distinct,
    NotDistinct,
    Nullif,
    In,
    Like,
    Ilike,
    Similar,
    Between,
    NotBetween,
    BetweenSym,
    NotBetweenSym,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AExpr {
    pub kind: AExprKind,
    /// Possibly-qualified operator name.
    pub name: Vec<String>,
    pub lexpr: Option<Node>,
    pub rexpr: Option<Node>,
    /// For `IN (...)`: the locations of the parentheses; else 0 (as makeNode leaves them).
    pub rexpr_list_start: Loc,
    pub rexpr_list_end: Loc,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoolExprType {
    And,
    Or,
    Not,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoolExpr {
    pub boolop: BoolExprType,
    pub args: Vec<Node>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypeCast {
    pub arg: Node,
    pub type_name: TypeName,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CollateClause {
    /// None inside a column definition's `COLLATE`.
    pub arg: Option<Node>,
    pub collname: Vec<String>,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CoercionForm {
    #[default]
    ExplicitCall,
    ExplicitCast,
    ImplicitCast,
    SqlSyntax,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FuncCall {
    pub funcname: Vec<String>,
    pub args: Vec<Node>,
    pub agg_order: Vec<SortBy>,
    pub agg_star: bool,
    pub agg_distinct: bool,
    pub func_variadic: bool,
    pub funcformat: CoercionForm,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NamedArgExpr {
    pub arg: Node,
    pub name: String,
    /// Always -1 from the grammar.
    pub argnumber: i32,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AIndices {
    pub is_slice: bool,
    pub lidx: Option<Node>,
    pub uidx: Option<Node>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum IndirectionEl {
    String(String),
    AStar,
    AIndices(Box<AIndices>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct AIndirection {
    pub arg: Node,
    pub indirection: Vec<IndirectionEl>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AArrayExpr {
    pub elements: Vec<Node>,
    pub list_start: Loc,
    pub list_end: Loc,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubLinkType {
    Exists,
    All,
    Any,
    Expr,
    Array,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SubLink {
    pub sub_link_type: SubLinkType,
    pub testexpr: Option<Node>,
    /// Operator for ANY/ALL; empty for `IN` (that's how `IN` is told apart from `= ANY`).
    pub oper_name: Vec<String>,
    pub subselect: SelectStmt,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CaseWhen {
    pub expr: Node,
    pub result: Node,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CaseExpr {
    pub arg: Option<Node>,
    pub args: Vec<CaseWhen>,
    pub defresult: Option<Node>,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NullTestType {
    IsNull,
    IsNotNull,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NullTest {
    pub arg: Node,
    pub nulltesttype: NullTestType,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoolTestType {
    IsTrue,
    IsNotTrue,
    IsFalse,
    IsNotFalse,
    IsUnknown,
    IsNotUnknown,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BooleanTest {
    pub arg: Node,
    pub booltesttype: BoolTestType,
    pub location: Loc,
}

/// `ROW(...)` has `row_format` ExplicitCall, `(a, b)` ImplicitCast (gram.y's "abuse").
#[derive(Clone, Debug, PartialEq)]
pub struct RowExpr {
    pub args: Vec<Node>,
    pub row_format: CoercionForm,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CoalesceExpr {
    pub args: Vec<Node>,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MinMaxOp {
    IsGreatest,
    IsLeast,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MinMaxExpr {
    pub op: MinMaxOp,
    pub args: Vec<Node>,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SqlValueFunctionOp {
    CurrentDate,
    CurrentTime,
    CurrentTimeN,
    CurrentTimestamp,
    CurrentTimestampN,
    Localtime,
    LocaltimeN,
    Localtimestamp,
    LocaltimestampN,
    CurrentRole,
    CurrentUser,
    User,
    SessionUser,
    CurrentCatalog,
    CurrentSchema,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SqlValueFunction {
    pub op: SqlValueFunctionOp,
    /// Precision for the `_N` forms, else -1.
    pub typmod: i32,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SetToDefault {
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DefElem {
    pub defname: String,
    pub arg: Node,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct TypeName {
    pub names: Vec<String>,
    pub setof: bool,
    pub typmods: Vec<Node>,
    /// -1 for `[]`.
    pub array_bounds: Vec<i32>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResTarget {
    pub name: Option<String>,
    pub indirection: Vec<IndirectionEl>,
    pub val: Option<Node>,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SortByDir {
    #[default]
    Default,
    Asc,
    Desc,
    Using,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SortByNulls {
    #[default]
    Default,
    First,
    Last,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SortBy {
    pub node: Node,
    pub sortby_dir: SortByDir,
    pub sortby_nulls: SortByNulls,
    pub use_op: Vec<String>,
    /// Location of the USING operator, else -1.
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Alias {
    pub aliasname: String,
    pub colnames: Vec<String>,
}

/// `relpersistence` values (pg_class.h).
pub const RELPERSISTENCE_PERMANENT: u8 = b'p';
pub const RELPERSISTENCE_UNLOGGED: u8 = b'u';
pub const RELPERSISTENCE_TEMP: u8 = b't';

#[derive(Clone, Debug, PartialEq)]
pub struct RangeVar {
    pub catalogname: Option<String>,
    pub schemaname: Option<String>,
    pub relname: String,
    pub inh: bool,
    pub relpersistence: u8,
    pub alias: Option<Alias>,
    pub location: Loc,
}

/// A FROM-clause item.
#[derive(Clone, Debug, PartialEq)]
pub enum TableRef {
    RangeVar(RangeVar),
    RangeSubselect(Box<RangeSubselect>),
    RangeFunction(Box<RangeFunction>),
    JoinExpr(Box<JoinExpr>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct RangeSubselect {
    pub lateral: bool,
    pub subquery: SelectStmt,
    pub alias: Option<Alias>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RangeFunction {
    pub lateral: bool,
    pub ordinality: bool,
    pub is_rowsfrom: bool,
    /// One function call per entry (upstream: list of (func, coldeflist) pairs;
    /// column definition lists aren't parsed yet).
    pub functions: Vec<Node>,
    pub alias: Option<Alias>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinType {
    Inner,
    Left,
    Full,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JoinExpr {
    pub jointype: JoinType,
    pub is_natural: bool,
    pub larg: TableRef,
    pub rarg: TableRef,
    pub using_clause: Vec<String>,
    pub join_using_alias: Option<Alias>,
    pub quals: Option<Node>,
    pub alias: Option<Alias>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SetOperation {
    #[default]
    None,
    Union,
    Intersect,
    Except,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LimitOption {
    #[default]
    Count,
    WithTies,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct SelectStmt {
    /// None: no DISTINCT. `Some(vec![])`: plain DISTINCT (upstream's
    /// `list_make1(NIL)`). Otherwise the DISTINCT ON expressions.
    pub distinct_clause: Option<Vec<Node>>,
    pub target_list: Vec<ResTarget>,
    pub from_clause: Vec<TableRef>,
    pub where_clause: Option<Node>,
    pub group_clause: Vec<Node>,
    pub group_distinct: bool,
    pub having_clause: Option<Node>,
    pub values_lists: Vec<Vec<Node>>,
    pub sort_clause: Vec<SortBy>,
    pub limit_offset: Option<Node>,
    pub limit_count: Option<Node>,
    pub limit_option: LimitOption,
    pub op: SetOperation,
    pub all: bool,
    pub larg: Option<Box<SelectStmt>>,
    pub rarg: Option<Box<SelectStmt>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReturningClause {
    pub exprs: Vec<ResTarget>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InsertStmt {
    pub relation: RangeVar,
    /// Target columns: `name` and `indirection` set, `val` None.
    pub cols: Vec<ResTarget>,
    /// None for DEFAULT VALUES.
    pub select_stmt: Option<SelectStmt>,
    pub returning_clause: Option<ReturningClause>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UpdateStmt {
    pub relation: RangeVar,
    pub target_list: Vec<ResTarget>,
    pub where_clause: Option<Node>,
    pub from_clause: Vec<TableRef>,
    pub returning_clause: Option<ReturningClause>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeleteStmt {
    pub relation: RangeVar,
    pub using_clause: Vec<TableRef>,
    pub where_clause: Option<Node>,
    pub returning_clause: Option<ReturningClause>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TableElt {
    ColumnDef(ColumnDef),
    Constraint(Constraint),
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateStmt {
    pub relation: RangeVar,
    pub table_elts: Vec<TableElt>,
    pub inh_relations: Vec<RangeVar>,
    pub if_not_exists: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnDef {
    pub colname: String,
    pub type_name: TypeName,
    /// Always true from the grammar.
    pub is_local: bool,
    pub coll_clause: Option<CollateClause>,
    pub constraints: Vec<Constraint>,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConstrType {
    Null,
    NotNull,
    Default,
    Check,
    Primary,
    Unique,
}

/// Flag defaults follow gram.y exactly (e.g. `is_enforced` stays false for
/// UNIQUE/PRIMARY KEY, which never set it).
#[derive(Clone, Debug, PartialEq)]
pub struct Constraint {
    pub contype: ConstrType,
    pub conname: Option<String>,
    pub deferrable: bool,
    pub initdeferred: bool,
    pub is_enforced: bool,
    pub skip_validation: bool,
    pub initially_valid: bool,
    pub is_no_inherit: bool,
    /// CHECK or DEFAULT expression.
    pub raw_expr: Option<Node>,
    pub nulls_not_distinct: bool,
    /// Column names for table-level UNIQUE/PRIMARY KEY.
    pub keys: Vec<String>,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectType {
    Collation,
    Conversion,
    ForeignTable,
    Index,
    Matview,
    Sequence,
    StatisticExt,
    Table,
    TsConfiguration,
    TsDictionary,
    TsParser,
    TsTemplate,
    View,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropBehavior {
    Restrict,
    Cascade,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DropStmt {
    pub objects: Vec<Vec<String>>,
    pub remove_type: ObjectType,
    pub behavior: DropBehavior,
    pub missing_ok: bool,
    pub concurrent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransactionStmtKind {
    Begin,
    Start,
    Commit,
    Rollback,
    Savepoint,
    Release,
    RollbackTo,
    Prepare,
    CommitPrepared,
    RollbackPrepared,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TransactionStmt {
    pub kind: TransactionStmtKind,
    pub options: Vec<DefElem>,
    pub savepoint_name: Option<String>,
    pub gid: Option<String>,
    pub chain: bool,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VariableSetKind {
    Value,
    Default,
    Current,
    Multi,
    Reset,
    ResetAll,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VariableSetStmt {
    pub kind: VariableSetKind,
    pub name: Option<String>,
    /// A_Const nodes (TypeCast for `SET TIME ZONE INTERVAL ...`, DefElem for
    /// `SET TRANSACTION ...`).
    pub args: Vec<Node>,
    pub jumble_args: bool,
    pub is_local: bool,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VariableShowStmt {
    pub name: String,
}

impl Node {
    /// `exprLocation` (nodeFuncs.c) for the node kinds the grammar makes. Used
    /// for error cursors such as "multiple ORDER BY clauses not allowed".
    pub fn location(&self) -> Loc {
        match self {
            Node::AConst(n) => n.location,
            Node::ColumnRef(n) => n.location,
            Node::ParamRef(n) => n.location,
            Node::AExpr(n) => leftmost(n.location, opt_loc(&n.lexpr)),
            Node::BoolExpr(n) => leftmost(n.location, list_loc(&n.args)),
            Node::TypeCast(n) => {
                leftmost(leftmost(n.arg.location(), n.type_name.location), n.location)
            }
            Node::CollateClause(n) => opt_loc(&n.arg),
            Node::FuncCall(n) => leftmost(n.location, list_loc(&n.args)),
            Node::NamedArgExpr(n) => leftmost(n.location, n.arg.location()),
            Node::AIndirection(_) => -1,
            Node::AArrayExpr(n) => n.location,
            Node::SubLink(n) => leftmost(opt_loc(&n.testexpr), n.location),
            Node::CaseExpr(n) => n.location,
            Node::NullTest(n) => leftmost(n.location, n.arg.location()),
            Node::BooleanTest(n) => leftmost(n.location, n.arg.location()),
            Node::RowExpr(n) => n.location,
            Node::CoalesceExpr(n) => n.location,
            Node::MinMaxExpr(n) => n.location,
            Node::SqlValueFunction(n) => n.location,
            Node::SetToDefault(n) => n.location,
            Node::DefElem(n) => n.location,
            Node::List(l) => list_loc(l),
        }
    }
}

/// nodeFuncs.c leftmostLoc.
fn leftmost(a: Loc, b: Loc) -> Loc {
    if a < 0 {
        b
    } else if b < 0 {
        a
    } else {
        a.min(b)
    }
}

fn opt_loc(n: &Option<Node>) -> Loc {
    n.as_ref().map_or(-1, Node::location)
}

/// exprLocation of a List: the first member that has a location.
pub(crate) fn list_loc(l: &[Node]) -> Loc {
    l.iter().map(Node::location).find(|&l| l >= 0).unwrap_or(-1)
}
