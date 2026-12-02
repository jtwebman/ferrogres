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
//!
//! Utility statements live in [`utility`] (re-exported here).

mod utility;
pub use utility::*;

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
    Merge(Box<MergeStmt>),
    AlterTable(Box<AlterTableStmt>),
    AlterTableMoveAll(Box<AlterTableMoveAllStmt>),
    AlterCollation(Box<AlterCollationStmt>),
    AlterDomain(Box<AlterDomainStmt>),
    Grant(Box<GrantStmt>),
    GrantRole(Box<GrantRoleStmt>),
    AlterDefaultPrivileges(Box<AlterDefaultPrivilegesStmt>),
    Copy(Box<CopyStmt>),
    CreateSchema(Box<CreateSchemaStmt>),
    CreateTableSpace(Box<CreateTableSpaceStmt>),
    DropTableSpace(Box<DropTableSpaceStmt>),
    AlterTableSpaceOptions(Box<AlterTableSpaceOptionsStmt>),
    CreateExtension(Box<CreateExtensionStmt>),
    AlterExtension(Box<AlterExtensionStmt>),
    AlterExtensionContents(Box<AlterExtensionContentsStmt>),
    CreateFdw(Box<CreateFdwStmt>),
    AlterFdw(Box<AlterFdwStmt>),
    CreateForeignServer(Box<CreateForeignServerStmt>),
    AlterForeignServer(Box<AlterForeignServerStmt>),
    CreateForeignTable(Box<CreateForeignTableStmt>),
    CreateUserMapping(Box<CreateUserMappingStmt>),
    AlterUserMapping(Box<AlterUserMappingStmt>),
    DropUserMapping(Box<DropUserMappingStmt>),
    ImportForeignSchema(Box<ImportForeignSchemaStmt>),
    CreatePolicy(Box<CreatePolicyStmt>),
    AlterPolicy(Box<AlterPolicyStmt>),
    CreateAm(Box<CreateAmStmt>),
    CreateTrig(Box<CreateTrigStmt>),
    CreateEventTrig(Box<CreateEventTrigStmt>),
    AlterEventTrig(Box<AlterEventTrigStmt>),
    CreatePLang(Box<CreatePLangStmt>),
    CreateRole(Box<CreateRoleStmt>),
    AlterRole(Box<AlterRoleStmt>),
    AlterRoleSet(Box<AlterRoleSetStmt>),
    DropRole(Box<DropRoleStmt>),
    CreateSeq(Box<CreateSeqStmt>),
    AlterSeq(Box<AlterSeqStmt>),
    Define(Box<DefineStmt>),
    CreateDomain(Box<CreateDomainStmt>),
    CreateOpClass(Box<CreateOpClassStmt>),
    CreateOpFamily(Box<CreateOpFamilyStmt>),
    AlterOpFamily(Box<AlterOpFamilyStmt>),
    Truncate(Box<TruncateStmt>),
    Comment(Box<CommentStmt>),
    SecLabel(Box<SecLabelStmt>),
    DeclareCursor(Box<DeclareCursorStmt>),
    ClosePortal(Box<ClosePortalStmt>),
    Fetch(Box<FetchStmt>),
    Index(Box<IndexStmt>),
    CreateStats(Box<CreateStatsStmt>),
    AlterStats(Box<AlterStatsStmt>),
    CreateFunction(Box<CreateFunctionStmt>),
    AlterFunction(Box<AlterFunctionStmt>),
    Do(Box<DoStmt>),
    Call(Box<CallStmt>),
    Rename(Box<RenameStmt>),
    AlterObjectDepends(Box<AlterObjectDependsStmt>),
    AlterObjectSchema(Box<AlterObjectSchemaStmt>),
    AlterOwner(Box<AlterOwnerStmt>),
    AlterOperator(Box<AlterOperatorStmt>),
    AlterType(Box<AlterTypeStmt>),
    Rule(Box<RuleStmt>),
    Notify(Box<NotifyStmt>),
    Listen(Box<ListenStmt>),
    Unlisten(Box<UnlistenStmt>),
    CompositeType(Box<CompositeTypeStmt>),
    CreateEnum(Box<CreateEnumStmt>),
    CreateRange(Box<CreateRangeStmt>),
    AlterEnum(Box<AlterEnumStmt>),
    View(Box<ViewStmt>),
    Load(Box<LoadStmt>),
    Createdb(Box<CreatedbStmt>),
    AlterDatabase(Box<AlterDatabaseStmt>),
    AlterDatabaseRefreshColl(Box<AlterDatabaseRefreshCollStmt>),
    AlterDatabaseSet(Box<AlterDatabaseSetStmt>),
    Dropdb(Box<DropdbStmt>),
    AlterSystem(Box<AlterSystemStmt>),
    Vacuum(Box<VacuumStmt>),
    Repack(Box<RepackStmt>),
    Explain(Box<ExplainStmt>),
    CreateTableAs(Box<CreateTableAsStmt>),
    RefreshMatView(Box<RefreshMatViewStmt>),
    CheckPoint(Box<CheckPointStmt>),
    Discard(Box<DiscardStmt>),
    Lock(Box<LockStmt>),
    ConstraintsSet(Box<ConstraintsSetStmt>),
    Reindex(Box<ReindexStmt>),
    CreateConversion(Box<CreateConversionStmt>),
    CreateCast(Box<CreateCastStmt>),
    CreateTransform(Box<CreateTransformStmt>),
    Prepare(Box<PrepareStmt>),
    Execute(Box<ExecuteStmt>),
    Deallocate(Box<DeallocateStmt>),
    DropOwned(Box<DropOwnedStmt>),
    ReassignOwned(Box<ReassignOwnedStmt>),
    AlterTSDictionary(Box<AlterTSDictionaryStmt>),
    AlterTSConfiguration(Box<AlterTSConfigurationStmt>),
    CreatePublication(Box<CreatePublicationStmt>),
    AlterPublication(Box<AlterPublicationStmt>),
    CreateSubscription(Box<CreateSubscriptionStmt>),
    AlterSubscription(Box<AlterSubscriptionStmt>),
    DropSubscription(Box<DropSubscriptionStmt>),
    Wait(Box<WaitStmt>),
    /// Only inside a CREATE FUNCTION body.
    Return(Box<ReturnStmt>),
    /// Only from [`crate::raw_parser_mode`]'s PL/pgSQL assignment modes.
    PLAssign(Box<PLAssignStmt>),
}

/// `name [indirection] := expr` (`PLAssignStmt`): a PL/pgSQL assignment.
#[derive(Clone, Debug, PartialEq)]
pub struct PLAssignStmt {
    pub name: String,
    pub indirection: Vec<IndirectionEl>,
    /// How many names of `name` + `indirection` make up the variable.
    pub nnames: i32,
    pub val: Box<SelectStmt>,
    pub location: Loc,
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
    /// In `VariableSetStmt.args` of `SET TRANSACTION ...`, and option lists
    /// nested in `DefElem.arg` / `AlterTableCmd.def`.
    DefElem(Box<DefElem>),
    /// A bare `List` where upstream puts one in a `Node *`: the right side of
    /// `IN (...)`, the two bounds of `BETWEEN`, qualified names in generic
    /// node fields.
    List(Vec<Node>),
    GroupingSet(GroupingSet),
    GroupingFunc(GroupingFunc),
    /// One column of `UPDATE ... SET (a, b) = row-expr`, in ResTarget.val.
    MultiAssignRef(Box<MultiAssignRef>),
    CurrentOfExpr(CurrentOfExpr),
    MergeSupportFunc(MergeSupportFunc),
    XmlExpr(Box<XmlExpr>),
    XmlSerialize(Box<XmlSerialize>),
    JsonObjectConstructor(Box<JsonObjectConstructor>),
    JsonArrayConstructor(Box<JsonArrayConstructor>),
    JsonArrayQueryConstructor(Box<JsonArrayQueryConstructor>),
    JsonObjectAgg(Box<JsonObjectAgg>),
    JsonArrayAgg(Box<JsonArrayAgg>),
    JsonParseExpr(Box<JsonParseExpr>),
    JsonScalarExpr(Box<JsonScalarExpr>),
    JsonSerializeExpr(Box<JsonSerializeExpr>),
    JsonFuncExpr(Box<JsonFuncExpr>),
    JsonIsPredicate(Box<JsonIsPredicate>),

    // ---- non-expression nodes, in generic `Node *` / `List *` fields ----
    /// The value nodes (`makeInteger`, `makeString`, ...): DefElem args,
    /// name lists.
    Integer(i32),
    Float(String),
    Boolean(bool),
    String(String),
    BitString(String),
    AStar,
    TypeName(Box<TypeName>),
    RoleSpec(RoleSpec),
    ObjectWithArgs(Box<ObjectWithArgs>),
    RangeVar(Box<RangeVar>),
    ColumnDef(Box<ColumnDef>),
    Constraint(Box<Constraint>),
    ATAlterConstraint(Box<ATAlterConstraint>),
    PartitionCmd(Box<PartitionCmd>),
    PartitionRangeDatum(Box<PartitionRangeDatum>),
    ReplicaIdentityStmt(ReplicaIdentityStmt),
    /// A statement in a node list (BEGIN ATOMIC bodies, `RETURN`).
    Stmt(Box<Stmt>),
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
    pub agg_filter: Option<Node>,
    pub over: Option<Box<WindowDef>>,
    /// `NO_NULLTREATMENT` (0), `PARSER_IGNORE_NULLS` (1), `PARSER_RESPECT_NULLS` (2).
    pub ignore_nulls: i32,
    pub agg_within_group: bool,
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

#[derive(Clone, Debug, PartialEq, Default)]
pub struct DefElem {
    pub defnamespace: Option<String>,
    pub defname: String,
    /// Usually a value node (Integer, Float, Boolean, String), TypeName,
    /// List, A_Star or RoleSpec; None where upstream has NULL.
    pub arg: Option<Node>,
    pub defaction: DefElemAction,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct TypeName {
    pub names: Vec<String>,
    pub setof: bool,
    /// `%TYPE`
    pub pct_type: bool,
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
    RangeTableSample(Box<RangeTableSample>),
    /// XMLTABLE
    RangeTableFunc(Box<RangeTableFunc>),
    JsonTable(Box<JsonTable>),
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
    /// One function call per entry. Upstream has a list of (func,
    /// coldeflist) pairs; the coldeflists are in `function_coldeflists`.
    pub functions: Vec<Node>,
    pub alias: Option<Alias>,
    /// Parallel to `functions`: each ROWS FROM item's `AS (coldeflist)`.
    pub function_coldeflists: Vec<Vec<ColumnDef>>,
    /// `AS [alias] (coldeflist)` after the function.
    pub coldeflist: Vec<ColumnDef>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinType {
    Inner,
    Left,
    Full,
    Right,
    /// Planner-only (pulled-up sublinks): EXISTS / IN, NOT EXISTS, and
    /// their mirror images with the sides swapped.
    Semi,
    Anti,
    RightSemi,
    RightAnti,
    /// An inner join whose outer (inner) side is a semi join's RHS made
    /// unique (`JOIN_UNIQUE_OUTER`/`JOIN_UNIQUE_INNER`); planner-only.
    UniqueOuter,
    UniqueInner,
    /// `JOIN_UNIQUE_INNER` with only part of the semi join's LHS outside,
    /// so not `inner_unique`; planner-only.
    UniqueInnerPartial,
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
    pub into_clause: Option<Box<IntoClause>>,
    pub target_list: Vec<ResTarget>,
    pub from_clause: Vec<TableRef>,
    pub where_clause: Option<Node>,
    pub group_clause: Vec<Node>,
    pub group_distinct: bool,
    pub having_clause: Option<Node>,
    pub window_clause: Vec<WindowDef>,
    pub values_lists: Vec<Vec<Node>>,
    pub sort_clause: Vec<SortBy>,
    pub limit_offset: Option<Node>,
    pub limit_count: Option<Node>,
    pub limit_option: LimitOption,
    pub locking_clause: Vec<LockingClause>,
    pub with_clause: Option<WithClause>,
    pub op: SetOperation,
    pub all: bool,
    pub larg: Option<Box<SelectStmt>>,
    pub rarg: Option<Box<SelectStmt>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReturningClause {
    pub options: Vec<ReturningOption>,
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
    pub on_conflict_clause: Option<Box<OnConflictClause>>,
    pub with_clause: Option<WithClause>,
    pub override_: OverridingKind,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UpdateStmt {
    pub relation: RangeVar,
    pub target_list: Vec<ResTarget>,
    pub where_clause: Option<Node>,
    pub from_clause: Vec<TableRef>,
    pub returning_clause: Option<ReturningClause>,
    pub with_clause: Option<WithClause>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeleteStmt {
    pub relation: RangeVar,
    pub using_clause: Vec<TableRef>,
    pub where_clause: Option<Node>,
    pub returning_clause: Option<ReturningClause>,
    pub with_clause: Option<WithClause>,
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

// ---- window functions, grouping, CTEs, locking ----

/// `WINDOW` / `OVER` specification.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct WindowDef {
    pub name: Option<String>,
    pub refname: Option<String>,
    pub partition_clause: Vec<Node>,
    pub order_clause: Vec<SortBy>,
    /// `FRAMEOPTION_*` bits.
    pub frame_options: i32,
    pub start_offset: Option<Node>,
    pub end_offset: Option<Node>,
    pub location: Loc,
}

pub const FRAMEOPTION_NONDEFAULT: i32 = 0x00001;
pub const FRAMEOPTION_RANGE: i32 = 0x00002;
pub const FRAMEOPTION_ROWS: i32 = 0x00004;
pub const FRAMEOPTION_GROUPS: i32 = 0x00008;
pub const FRAMEOPTION_BETWEEN: i32 = 0x00010;
pub const FRAMEOPTION_START_UNBOUNDED_PRECEDING: i32 = 0x00020;
pub const FRAMEOPTION_END_UNBOUNDED_PRECEDING: i32 = 0x00040;
pub const FRAMEOPTION_START_UNBOUNDED_FOLLOWING: i32 = 0x00080;
pub const FRAMEOPTION_END_UNBOUNDED_FOLLOWING: i32 = 0x00100;
pub const FRAMEOPTION_START_CURRENT_ROW: i32 = 0x00200;
pub const FRAMEOPTION_END_CURRENT_ROW: i32 = 0x00400;
pub const FRAMEOPTION_START_OFFSET_PRECEDING: i32 = 0x00800;
pub const FRAMEOPTION_END_OFFSET_PRECEDING: i32 = 0x01000;
pub const FRAMEOPTION_START_OFFSET_FOLLOWING: i32 = 0x02000;
pub const FRAMEOPTION_END_OFFSET_FOLLOWING: i32 = 0x04000;
pub const FRAMEOPTION_EXCLUDE_CURRENT_ROW: i32 = 0x08000;
pub const FRAMEOPTION_EXCLUDE_GROUP: i32 = 0x10000;
pub const FRAMEOPTION_EXCLUDE_TIES: i32 = 0x20000;
pub const FRAMEOPTION_DEFAULTS: i32 =
    FRAMEOPTION_RANGE | FRAMEOPTION_START_UNBOUNDED_PRECEDING | FRAMEOPTION_END_CURRENT_ROW;

/// `FuncCall.ignore_nulls` values.
pub const NO_NULLTREATMENT: i32 = 0;
pub const PARSER_IGNORE_NULLS: i32 = 1;
pub const PARSER_RESPECT_NULLS: i32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupingSetKind {
    Empty,
    Simple,
    Rollup,
    Cube,
    Sets,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GroupingSet {
    pub kind: GroupingSetKind,
    pub content: Vec<Node>,
    pub location: Loc,
}

/// `GROUPING(...)`
#[derive(Clone, Debug, PartialEq)]
pub struct GroupingFunc {
    pub args: Vec<Node>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MultiAssignRef {
    pub source: Node,
    pub colno: i32,
    pub ncolumns: i32,
}

/// `WHERE CURRENT OF cursor` (`cvarno` is set by analysis).
#[derive(Clone, Debug, PartialEq)]
pub struct CurrentOfExpr {
    pub cursor_name: Option<String>,
    /// `$n` cursor parameter, else 0.
    pub cursor_param: i32,
}

/// `MERGE_ACTION()`
#[derive(Clone, Debug, PartialEq)]
pub struct MergeSupportFunc {
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LockClauseStrength {
    None,
    ForKeyShare,
    ForShare,
    ForNoKeyUpdate,
    ForUpdate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockWaitPolicy {
    Block,
    Skip,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LockingClause {
    pub locked_rels: Vec<RangeVar>,
    pub strength: LockClauseStrength,
    pub wait_policy: LockWaitPolicy,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WithClause {
    pub ctes: Vec<CommonTableExpr>,
    pub recursive: bool,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CTEMaterialize {
    #[default]
    Default,
    Always,
    Never,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CTESearchClause {
    pub search_col_list: Vec<String>,
    pub search_breadth_first: bool,
    pub search_seq_column: String,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CTECycleClause {
    pub cycle_col_list: Vec<String>,
    pub cycle_mark_column: String,
    /// None when not given (`TRUE`/`FALSE` defaults are filled in by analysis).
    pub cycle_mark_value: Option<Node>,
    pub cycle_mark_default: Option<Node>,
    pub cycle_path_column: String,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommonTableExpr {
    pub ctename: String,
    pub aliascolnames: Vec<String>,
    pub ctematerialized: CTEMaterialize,
    /// SELECT, INSERT, UPDATE, DELETE or MERGE.
    pub ctequery: Box<Stmt>,
    pub search_clause: Option<CTESearchClause>,
    pub cycle_clause: Option<CTECycleClause>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InferClause {
    pub index_elems: Vec<IndexElem>,
    pub where_clause: Option<Node>,
    pub conname: Option<String>,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnConflictAction {
    None,
    Nothing,
    Update,
    Select,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OnConflictClause {
    pub action: OnConflictAction,
    pub infer: Option<InferClause>,
    /// For `DO SELECT [FOR ...]`; `None` strength otherwise.
    pub lock_strength: LockClauseStrength,
    pub target_list: Vec<ResTarget>,
    pub where_clause: Option<Node>,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OverridingKind {
    #[default]
    NotSet,
    UserValue,
    SystemValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReturningOptionKind {
    Old,
    New,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReturningOption {
    pub option: ReturningOptionKind,
    pub value: String,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeMatchKind {
    Matched,
    NotMatchedBySource,
    NotMatchedByTarget,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MergeWhenClause {
    pub match_kind: MergeMatchKind,
    /// Update, Insert, Delete or Nothing.
    pub command_type: CmdType,
    pub override_: OverridingKind,
    pub condition: Option<Node>,
    /// SET list (UPDATE) or column list (INSERT).
    pub target_list: Vec<ResTarget>,
    /// INSERT VALUES; empty for DEFAULT VALUES.
    pub values: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MergeStmt {
    pub relation: RangeVar,
    pub source_relation: TableRef,
    pub join_condition: Node,
    pub merge_when_clauses: Vec<MergeWhenClause>,
    pub returning_clause: Option<ReturningClause>,
    pub with_clause: Option<WithClause>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartitionRangeDatumKind {
    Minvalue,
    Value,
    Maxvalue,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PartitionRangeDatum {
    pub kind: PartitionRangeDatumKind,
    pub value: Option<Node>,
    pub location: Loc,
}

// ---- FROM items ----

#[derive(Clone, Debug, PartialEq)]
pub struct RangeTableSample {
    pub relation: TableRef,
    pub method: Vec<String>,
    pub args: Vec<Node>,
    pub repeatable: Option<Node>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RangeTableFunc {
    pub lateral: bool,
    pub docexpr: Node,
    pub rowexpr: Node,
    /// ResTargets: `name` None for DEFAULT.
    pub namespaces: Vec<ResTarget>,
    pub columns: Vec<RangeTableFuncCol>,
    pub alias: Option<Alias>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct RangeTableFuncCol {
    pub colname: String,
    pub type_name: Option<TypeName>,
    pub for_ordinality: bool,
    pub is_not_null: bool,
    pub colexpr: Option<Node>,
    pub coldefexpr: Option<Node>,
    pub location: Loc,
}

// ---- XML ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XmlExprOp {
    Concat,
    Element,
    Forest,
    Parse,
    Pi,
    Root,
    Serialize,
    Document,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum XmlOptionType {
    #[default]
    Document,
    Content,
}

#[derive(Clone, Debug, PartialEq)]
pub struct XmlExpr {
    pub op: XmlExprOp,
    pub name: Option<String>,
    /// ResTargets (XMLELEMENT attributes, XMLFOREST items).
    pub named_args: Vec<ResTarget>,
    pub args: Vec<Node>,
    pub xmloption: XmlOptionType,
    pub indent: bool,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct XmlSerialize {
    pub xmloption: XmlOptionType,
    pub expr: Node,
    pub type_name: TypeName,
    pub indent: bool,
    pub location: Loc,
}

// ---- SQL/JSON ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum JsonEncoding {
    #[default]
    Default,
    Utf8,
    Utf16,
    Utf32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum JsonFormatType {
    #[default]
    Default,
    Json,
    Jsonb,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonFormat {
    pub format_type: JsonFormatType,
    pub encoding: JsonEncoding,
    pub location: Loc,
}

/// The `RETURNING type [FORMAT ...]` of a JSON constructor/function.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonOutput {
    pub type_name: TypeName,
    /// `returning->format`; `typid`/`typmod` are left to analysis.
    pub format: JsonFormat,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonValueExpr {
    pub raw_expr: Node,
    pub format: JsonFormat,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonKeyValue {
    pub key: Node,
    pub value: JsonValueExpr,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonObjectConstructor {
    pub exprs: Vec<JsonKeyValue>,
    pub output: Option<JsonOutput>,
    pub absent_on_null: bool,
    pub unique: bool,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonArrayConstructor {
    pub exprs: Vec<JsonValueExpr>,
    pub output: Option<JsonOutput>,
    pub absent_on_null: bool,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonArrayQueryConstructor {
    pub query: SelectStmt,
    pub output: Option<JsonOutput>,
    pub format: JsonFormat,
    pub absent_on_null: bool,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonAggConstructor {
    pub output: Option<JsonOutput>,
    pub agg_filter: Option<Node>,
    pub agg_order: Vec<SortBy>,
    pub over: Option<Box<WindowDef>>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonObjectAgg {
    pub constructor: JsonAggConstructor,
    pub arg: JsonKeyValue,
    pub absent_on_null: bool,
    pub unique: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonArrayAgg {
    pub constructor: JsonAggConstructor,
    pub arg: JsonValueExpr,
    pub absent_on_null: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonParseExpr {
    pub expr: JsonValueExpr,
    pub output: Option<JsonOutput>,
    pub unique_keys: bool,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonScalarExpr {
    pub expr: Node,
    pub output: Option<JsonOutput>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonSerializeExpr {
    pub expr: JsonValueExpr,
    pub output: Option<JsonOutput>,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonValueType {
    Any,
    Object,
    Array,
    Scalar,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonIsPredicate {
    pub expr: Node,
    pub format: JsonFormat,
    pub item_type: JsonValueType,
    pub unique_keys: bool,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum JsonWrapper {
    #[default]
    Unspec,
    None,
    Conditional,
    Unconditional,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum JsonQuotes {
    #[default]
    Unspec,
    Keep,
    Omit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonBehaviorType {
    Null,
    Error,
    Empty,
    True,
    False,
    Unknown,
    EmptyArray,
    EmptyObject,
    Default,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonBehavior {
    pub btype: JsonBehaviorType,
    pub expr: Option<Node>,
    pub coerce: bool,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonExprOp {
    Exists,
    Query,
    Value,
    Table,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonArgument {
    pub val: JsonValueExpr,
    pub name: String,
}

/// JSON_EXISTS / JSON_QUERY / JSON_VALUE.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonFuncExpr {
    pub op: JsonExprOp,
    pub column_name: Option<String>,
    pub context_item: JsonValueExpr,
    pub pathspec: Node,
    pub passing: Vec<JsonArgument>,
    pub output: Option<JsonOutput>,
    pub on_empty: Option<JsonBehavior>,
    pub on_error: Option<JsonBehavior>,
    pub wrapper: JsonWrapper,
    pub quotes: JsonQuotes,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonTablePathSpec {
    pub string: Node,
    pub name: Option<String>,
    pub name_location: Loc,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonTable {
    pub context_item: JsonValueExpr,
    pub pathspec: JsonTablePathSpec,
    pub passing: Vec<JsonArgument>,
    pub columns: Vec<JsonTableColumn>,
    pub on_error: Option<JsonBehavior>,
    pub alias: Option<Alias>,
    pub lateral: bool,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonTableColumnType {
    ForOrdinality,
    Regular,
    Exists,
    Formatted,
    Nested,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonTableColumn {
    pub coltype: JsonTableColumnType,
    pub name: Option<String>,
    pub type_name: Option<TypeName>,
    pub pathspec: Option<JsonTablePathSpec>,
    pub format: Option<JsonFormat>,
    pub wrapper: JsonWrapper,
    pub quotes: JsonQuotes,
    pub columns: Vec<JsonTableColumn>,
    pub on_empty: Option<JsonBehavior>,
    pub on_error: Option<JsonBehavior>,
    pub location: Loc,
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
            Node::GroupingSet(n) => n.location,
            Node::GroupingFunc(n) => n.location,
            Node::MultiAssignRef(n) => n.source.location(),
            Node::MergeSupportFunc(n) => n.location,
            Node::XmlExpr(n) => n.location,
            Node::XmlSerialize(n) => n.location,
            Node::JsonObjectConstructor(n) => n.location,
            Node::JsonArrayConstructor(n) => n.location,
            Node::JsonArrayQueryConstructor(n) => n.location,
            Node::JsonObjectAgg(n) => n.constructor.location,
            Node::JsonArrayAgg(n) => n.constructor.location,
            Node::JsonParseExpr(n) => n.location,
            Node::JsonScalarExpr(n) => n.location,
            Node::JsonSerializeExpr(n) => n.location,
            Node::JsonFuncExpr(n) => n.location,
            Node::JsonIsPredicate(n) => n.location,
            Node::TypeName(n) => n.location,
            Node::RoleSpec(n) => n.location,
            Node::RangeVar(n) => n.location,
            Node::ColumnDef(n) => n.location,
            Node::Constraint(n) => n.location,
            Node::PartitionRangeDatum(n) => n.location,
            Node::CurrentOfExpr(_)
            | Node::Integer(_)
            | Node::Float(_)
            | Node::Boolean(_)
            | Node::String(_)
            | Node::BitString(_)
            | Node::AStar
            | Node::ObjectWithArgs(_)
            | Node::ATAlterConstraint(_)
            | Node::PartitionCmd(_)
            | Node::ReplicaIdentityStmt(_)
            | Node::Stmt(_) => -1,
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
