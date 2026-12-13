//! Utility (non-optimizable) statements and their parts, from parsenodes.h.
//!
//! Conventions as in the parent module, plus: where upstream has a `Node *`
//! or `List *` holding mixed node types (`DefElem.arg`, `AlterTableCmd.def`,
//! `DropStmt.objects`, `CommentStmt.object`, ...) the field is a [`Node`]; a
//! qualified name there is a `Node::List` of `Node::String`. `char` codes
//! (`relpersistence`, `fk_matchtype`, ...) are `u8`; an unset one is 0.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DefElemAction {
    #[default]
    Unspec,
    Set,
    Add,
    Drop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoleSpecType {
    CString,
    CurrentRole,
    CurrentUser,
    SessionUser,
    Public,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RoleSpec {
    pub roletype: RoleSpecType,
    /// Only for `CString`.
    pub rolename: Option<String>,
    pub location: Loc,
}

/// A function/operator/aggregate name with argument types.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ObjectWithArgs {
    pub objname: Vec<String>,
    /// None for `NONE` (a unary operator's missing side).
    pub objargs: Vec<Option<TypeName>>,
    pub objfuncargs: Vec<FunctionParameter>,
    pub args_unspecified: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FunctionParameterMode {
    #[default]
    In,
    Out,
    InOut,
    Variadic,
    Table,
    /// Not specified: IN, or OUT for procedures in some cases.
    Default,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FunctionParameter {
    pub name: Option<String>,
    pub arg_type: TypeName,
    pub mode: FunctionParameterMode,
    pub defexpr: Option<Node>,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OnCommitAction {
    #[default]
    Noop,
    PreserveRows,
    DeleteRows,
    Drop,
}

#[derive(Clone, Debug, PartialEq)]
pub struct IntoClause {
    pub rel: RangeVar,
    pub col_names: Vec<String>,
    pub access_method: Option<String>,
    pub options: Vec<DefElem>,
    pub on_commit: OnCommitAction,
    pub table_space_name: Option<String>,
    /// Always None from the grammar (set for CREATE MATERIALIZED VIEW later).
    pub skip_data: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TableLikeClause {
    pub relation: RangeVar,
    /// OR of the `CREATE_TABLE_LIKE_*` bits.
    pub options: u32,
}

pub const CREATE_TABLE_LIKE_COMMENTS: u32 = 1 << 0;
pub const CREATE_TABLE_LIKE_COMPRESSION: u32 = 1 << 1;
pub const CREATE_TABLE_LIKE_CONSTRAINTS: u32 = 1 << 2;
pub const CREATE_TABLE_LIKE_DEFAULTS: u32 = 1 << 3;
pub const CREATE_TABLE_LIKE_GENERATED: u32 = 1 << 4;
pub const CREATE_TABLE_LIKE_IDENTITY: u32 = 1 << 5;
pub const CREATE_TABLE_LIKE_INDEXES: u32 = 1 << 6;
pub const CREATE_TABLE_LIKE_STATISTICS: u32 = 1 << 7;
pub const CREATE_TABLE_LIKE_STORAGE: u32 = 1 << 8;
pub const CREATE_TABLE_LIKE_ALL: u32 = i32::MAX as u32;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct IndexElem {
    pub name: Option<String>,
    pub expr: Option<Node>,
    pub indexcolname: Option<String>,
    pub collation: Vec<String>,
    pub opclass: Vec<String>,
    pub opclassopts: Vec<DefElem>,
    pub ordering: SortByDir,
    pub nulls_ordering: SortByNulls,
    pub location: Loc,
}

/// `PARTITION_STRATEGY_*`
pub const PARTITION_STRATEGY_LIST: u8 = b'l';
pub const PARTITION_STRATEGY_RANGE: u8 = b'r';
pub const PARTITION_STRATEGY_HASH: u8 = b'h';

#[derive(Clone, Debug, PartialEq)]
pub struct PartitionElem {
    pub name: Option<String>,
    pub expr: Option<Node>,
    pub collation: Vec<String>,
    pub opclass: Vec<String>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PartitionSpec {
    pub strategy: u8,
    pub part_params: Vec<PartitionElem>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct PartitionBoundSpec {
    /// 0 for DEFAULT.
    pub strategy: u8,
    pub is_default: bool,
    pub modulus: i32,
    pub remainder: i32,
    pub listdatums: Vec<Node>,
    pub lowerdatums: Vec<Node>,
    pub upperdatums: Vec<Node>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PartitionCmd {
    pub name: RangeVar,
    pub bound: Option<PartitionBoundSpec>,
    pub concurrent: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateStmt {
    pub relation: RangeVar,
    pub table_elts: Vec<TableElt>,
    pub inh_relations: Vec<RangeVar>,
    pub if_not_exists: bool,
    pub partbound: Option<PartitionBoundSpec>,
    pub partspec: Option<PartitionSpec>,
    pub of_typename: Option<TypeName>,
    pub options: Vec<DefElem>,
    pub oncommit: OnCommitAction,
    pub tablespacename: Option<String>,
    pub access_method: Option<String>,
}

/// A CREATE TABLE element. (Upstream: a List of ColumnDef, Constraint and
/// TableLikeClause nodes.)
#[derive(Clone, Debug, PartialEq)]
pub enum TableElt {
    ColumnDef(ColumnDef),
    Constraint(Constraint),
    TableLikeClause(TableLikeClause),
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ColumnDef {
    pub colname: String,
    /// Empty `names` where upstream has NULL (`columnOptions` of typed tables
    /// and partitions: `a WITH OPTIONS ...`).
    pub type_name: TypeName,
    pub compression: Option<String>,
    /// Always true from the grammar.
    pub is_local: bool,
    pub storage_name: Option<String>,
    /// Only set for ALTER COLUMN TYPE ... USING.
    pub raw_default: Option<Node>,
    pub coll_clause: Option<CollateClause>,
    pub constraints: Vec<Constraint>,
    pub fdwoptions: Vec<DefElem>,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ConstrType {
    #[default]
    Null,
    NotNull,
    Default,
    Identity,
    Generated,
    Check,
    Primary,
    Unique,
    Exclusion,
    Foreign,
    AttrDeferrable,
    AttrNotDeferrable,
    AttrDeferred,
    AttrImmediate,
    AttrEnforced,
    AttrNotEnforced,
}

pub const FKCONSTR_ACTION_NOACTION: u8 = b'a';
pub const FKCONSTR_ACTION_RESTRICT: u8 = b'r';
pub const FKCONSTR_ACTION_CASCADE: u8 = b'c';
pub const FKCONSTR_ACTION_SETNULL: u8 = b'n';
pub const FKCONSTR_ACTION_SETDEFAULT: u8 = b'd';
pub const FKCONSTR_MATCH_FULL: u8 = b'f';
pub const FKCONSTR_MATCH_PARTIAL: u8 = b'p';
pub const FKCONSTR_MATCH_SIMPLE: u8 = b's';
pub const ATTRIBUTE_IDENTITY_ALWAYS: u8 = b'a';
pub const ATTRIBUTE_IDENTITY_BY_DEFAULT: u8 = b'd';
pub const ATTRIBUTE_GENERATED_STORED: u8 = b's';
pub const ATTRIBUTE_GENERATED_VIRTUAL: u8 = b'v';

/// Flag defaults follow gram.y exactly (e.g. `is_enforced` stays false for
/// UNIQUE/PRIMARY KEY, which never set it).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Constraint {
    pub contype: ConstrType,
    pub conname: Option<String>,
    pub deferrable: bool,
    pub initdeferred: bool,
    pub is_enforced: bool,
    pub skip_validation: bool,
    pub initially_valid: bool,
    pub is_no_inherit: bool,
    /// CHECK, DEFAULT or GENERATED expression.
    pub raw_expr: Option<Node>,
    pub generated_when: u8,
    pub generated_kind: u8,
    pub nulls_not_distinct: bool,
    /// Column names for table-level UNIQUE/PRIMARY KEY (and NOT NULL).
    pub keys: Vec<String>,
    pub without_overlaps: bool,
    pub including: Vec<String>,
    /// EXCLUDE: (IndexElem, operator name) pairs.
    pub exclusions: Vec<(IndexElem, Vec<String>)>,
    pub options: Vec<DefElem>,
    pub indexname: Option<String>,
    pub indexspace: Option<String>,
    pub access_method: Option<String>,
    pub where_clause: Option<Node>,
    pub pktable: Option<RangeVar>,
    pub fk_attrs: Vec<String>,
    pub pk_attrs: Vec<String>,
    pub fk_with_period: bool,
    pub pk_with_period: bool,
    pub fk_matchtype: u8,
    pub fk_upd_action: u8,
    pub fk_del_action: u8,
    pub fk_del_set_cols: Vec<String>,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectType {
    AccessMethod,
    Aggregate,
    Amop,
    Amproc,
    Attribute,
    Cast,
    Column,
    Collation,
    Conversion,
    Database,
    Default,
    Defacl,
    Domain,
    Domconstraint,
    EventTrigger,
    Extension,
    Fdw,
    ForeignServer,
    ForeignTable,
    Function,
    Index,
    Language,
    Largeobject,
    Matview,
    Opclass,
    Operator,
    Opfamily,
    ParameterAcl,
    Policy,
    Procedure,
    Publication,
    PublicationExcludedRel,
    PublicationNamespace,
    PublicationRel,
    Role,
    Routine,
    Rule,
    Schema,
    Sequence,
    Subscription,
    StatisticExt,
    Tabconstraint,
    Table,
    Tablespace,
    Transform,
    Trigger,
    TsConfiguration,
    TsDictionary,
    TsParser,
    TsTemplate,
    Type,
    UserMapping,
    View,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DropBehavior {
    #[default]
    Restrict,
    Cascade,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DropStmt {
    /// Per object: a name list (`Node::List` of `Node::String`), a
    /// `Node::String` (schemas, databases, ...), `Node::TypeName`,
    /// `Node::ObjectWithArgs`, or a `Node::List` of two TypeNames (casts).
    pub objects: Vec<Node>,
    pub remove_type: ObjectType,
    pub behavior: DropBehavior,
    pub missing_ok: bool,
    pub concurrent: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateSchemaStmt {
    pub schemaname: Option<String>,
    pub authrole: Option<RoleSpec>,
    pub schema_elts: Vec<Stmt>,
    pub if_not_exists: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterTableStmt {
    pub relation: RangeVar,
    pub cmds: Vec<AlterTableCmd>,
    pub objtype: ObjectType,
    pub missing_ok: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AlterTableType {
    #[default]
    AddColumn,
    AddColumnToView,
    ColumnDefault,
    CookedColumnDefault,
    DropNotNull,
    SetNotNull,
    SetExpression,
    DropExpression,
    SetStatistics,
    SetOptions,
    ResetOptions,
    SetStorage,
    SetCompression,
    DropColumn,
    AddIndex,
    ReAddIndex,
    AddConstraint,
    ReAddConstraint,
    ReAddDomainConstraint,
    AlterConstraint,
    ValidateConstraint,
    AddIndexConstraint,
    DropConstraint,
    ReAddComment,
    AlterColumnType,
    AlterColumnGenericOptions,
    ChangeOwner,
    ClusterOn,
    DropCluster,
    SetLogged,
    SetUnLogged,
    DropOids,
    SetAccessMethod,
    SetTableSpace,
    SetRelOptions,
    ResetRelOptions,
    ReplaceRelOptions,
    EnableTrig,
    EnableAlwaysTrig,
    EnableReplicaTrig,
    DisableTrig,
    EnableTrigAll,
    DisableTrigAll,
    EnableTrigUser,
    DisableTrigUser,
    EnableRule,
    EnableAlwaysRule,
    EnableReplicaRule,
    DisableRule,
    AddInherit,
    DropInherit,
    AddOf,
    DropOf,
    ReplicaIdentity,
    EnableRowSecurity,
    DisableRowSecurity,
    ForceRowSecurity,
    NoForceRowSecurity,
    GenericOptions,
    AttachPartition,
    DetachPartition,
    DetachPartitionFinalize,
    AddIdentity,
    SetIdentity,
    DropIdentity,
    ReAddStatistics,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct AlterTableCmd {
    pub subtype: AlterTableType,
    pub name: Option<String>,
    pub num: i16,
    pub newowner: Option<RoleSpec>,
    /// ColumnDef, Constraint, ATAlterConstraint, PartitionCmd,
    /// ReplicaIdentityStmt, RangeVar, TypeName, List of DefElem, String,
    /// Integer, or an expression.
    pub def: Option<Node>,
    pub behavior: DropBehavior,
    pub missing_ok: bool,
    /// Always false from the grammar.
    pub recurse: bool,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ATAlterConstraint {
    pub conname: String,
    pub alter_enforceability: bool,
    pub is_enforced: bool,
    pub alter_deferrability: bool,
    pub deferrable: bool,
    pub initdeferred: bool,
    pub alter_inheritability: bool,
    pub noinherit: bool,
}

pub const REPLICA_IDENTITY_DEFAULT: u8 = b'd';
pub const REPLICA_IDENTITY_NOTHING: u8 = b'n';
pub const REPLICA_IDENTITY_FULL: u8 = b'f';
pub const REPLICA_IDENTITY_INDEX: u8 = b'i';

#[derive(Clone, Debug, PartialEq)]
pub struct ReplicaIdentityStmt {
    pub identity_type: u8,
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterTableMoveAllStmt {
    pub orig_tablespacename: String,
    pub objtype: ObjectType,
    pub roles: Vec<RoleSpec>,
    pub new_tablespacename: String,
    pub nowait: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterCollationStmt {
    pub collname: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlterDomainType {
    AlterDefault,
    DropNotNull,
    SetNotNull,
    AddConstraint,
    DropConstraint,
    ValidateConstraint,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterDomainStmt {
    pub subtype: AlterDomainType,
    pub type_name: Vec<String>,
    pub name: Option<String>,
    pub def: Option<Node>,
    pub behavior: DropBehavior,
    pub missing_ok: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantTargetType {
    Object,
    AllInSchema,
    Defaults,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GrantStmt {
    pub is_grant: bool,
    pub targtype: GrantTargetType,
    pub objtype: ObjectType,
    /// RangeVars, name lists, Strings, ObjectWithArgs, TypeNames, or
    /// large object numbers (Integer/Float), by `objtype`.
    pub objects: Vec<Node>,
    /// Empty means ALL PRIVILEGES.
    pub privileges: Vec<AccessPriv>,
    pub grantees: Vec<RoleSpec>,
    pub grant_option: bool,
    pub grantor: Option<RoleSpec>,
    pub behavior: DropBehavior,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AccessPriv {
    /// None for `ALL [PRIVILEGES] (cols)`.
    pub priv_name: Option<String>,
    pub cols: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GrantRoleStmt {
    pub granted_roles: Vec<AccessPriv>,
    pub grantee_roles: Vec<RoleSpec>,
    pub is_grant: bool,
    pub opt: Vec<DefElem>,
    pub grantor: Option<RoleSpec>,
    pub behavior: DropBehavior,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterDefaultPrivilegesStmt {
    pub options: Vec<DefElem>,
    pub action: GrantStmt,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CopyStmt {
    pub relation: Option<RangeVar>,
    pub query: Option<Box<Stmt>>,
    pub attlist: Vec<String>,
    pub is_from: bool,
    pub is_program: bool,
    /// None for STDIN/STDOUT.
    pub filename: Option<String>,
    pub options: Vec<DefElem>,
    pub where_clause: Option<Node>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateTableSpaceStmt {
    pub tablespacename: String,
    pub owner: Option<RoleSpec>,
    pub location: String,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DropTableSpaceStmt {
    pub tablespacename: String,
    pub missing_ok: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterTableSpaceOptionsStmt {
    pub tablespacename: String,
    pub options: Vec<DefElem>,
    pub is_reset: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateExtensionStmt {
    pub extname: String,
    pub if_not_exists: bool,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterExtensionStmt {
    pub extname: String,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterExtensionContentsStmt {
    pub extname: String,
    /// +1 = add, -1 = drop.
    pub action: i32,
    pub objtype: ObjectType,
    pub object: Node,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateFdwStmt {
    pub fdwname: String,
    pub func_options: Vec<DefElem>,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterFdwStmt {
    pub fdwname: String,
    pub func_options: Vec<DefElem>,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateForeignServerStmt {
    pub servername: String,
    pub servertype: Option<String>,
    pub version: Option<String>,
    pub fdwname: String,
    pub if_not_exists: bool,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterForeignServerStmt {
    pub servername: String,
    pub version: Option<String>,
    pub options: Vec<DefElem>,
    pub has_version: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateForeignTableStmt {
    pub base: CreateStmt,
    pub servername: String,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateUserMappingStmt {
    pub user: RoleSpec,
    pub servername: String,
    pub if_not_exists: bool,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterUserMappingStmt {
    pub user: RoleSpec,
    pub servername: String,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DropUserMappingStmt {
    pub user: RoleSpec,
    pub servername: String,
    pub missing_ok: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportForeignSchemaType {
    All,
    LimitTo,
    Except,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImportForeignSchemaStmt {
    pub server_name: String,
    pub remote_schema: String,
    pub local_schema: String,
    pub list_type: ImportForeignSchemaType,
    pub table_list: Vec<RangeVar>,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreatePolicyStmt {
    pub policy_name: String,
    pub table: RangeVar,
    pub cmd_name: String,
    pub permissive: bool,
    pub roles: Vec<RoleSpec>,
    pub qual: Option<Node>,
    pub with_check: Option<Node>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterPolicyStmt {
    pub policy_name: String,
    pub table: RangeVar,
    pub roles: Vec<RoleSpec>,
    pub qual: Option<Node>,
    pub with_check: Option<Node>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateAmStmt {
    pub amname: String,
    pub handler_name: Vec<String>,
    /// `AMTYPE_INDEX` ('i') or `AMTYPE_TABLE` ('t').
    pub amtype: u8,
}

pub const TRIGGER_TYPE_ROW: i16 = 1 << 0;
pub const TRIGGER_TYPE_BEFORE: i16 = 1 << 1;
pub const TRIGGER_TYPE_INSERT: i16 = 1 << 2;
pub const TRIGGER_TYPE_DELETE: i16 = 1 << 3;
pub const TRIGGER_TYPE_UPDATE: i16 = 1 << 4;
pub const TRIGGER_TYPE_TRUNCATE: i16 = 1 << 5;
pub const TRIGGER_TYPE_INSTEAD: i16 = 1 << 6;
pub const TRIGGER_TYPE_AFTER: i16 = 0;

#[derive(Clone, Debug, PartialEq)]
pub struct TriggerTransition {
    pub name: String,
    pub is_new: bool,
    pub is_table: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateTrigStmt {
    pub replace: bool,
    pub isconstraint: bool,
    pub trigname: String,
    pub relation: RangeVar,
    pub funcname: Vec<String>,
    /// String nodes.
    pub args: Vec<String>,
    pub row: bool,
    pub timing: i16,
    pub events: i16,
    pub columns: Vec<String>,
    pub when_clause: Option<Node>,
    pub transition_rels: Vec<TriggerTransition>,
    pub deferrable: bool,
    pub initdeferred: bool,
    pub constrrel: Option<RangeVar>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateEventTrigStmt {
    pub trigname: String,
    pub eventname: String,
    /// DefElems whose arg is a List of String.
    pub whenclause: Vec<DefElem>,
    pub funcname: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterEventTrigStmt {
    pub trigname: String,
    /// `TRIGGER_FIRES_*`: 'O', 'D', 'R', 'A'.
    pub tgenabled: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreatePLangStmt {
    pub replace: bool,
    pub plname: String,
    pub plhandler: Vec<String>,
    pub plinline: Vec<String>,
    pub plvalidator: Vec<String>,
    pub pltrusted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoleStmtType {
    Role,
    User,
    Group,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateRoleStmt {
    pub stmt_type: RoleStmtType,
    pub role: String,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterRoleStmt {
    pub role: RoleSpec,
    pub options: Vec<DefElem>,
    /// +1 = add members, -1 = drop members.
    pub action: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterRoleSetStmt {
    /// None for ALL.
    pub role: Option<RoleSpec>,
    pub database: Option<String>,
    pub setstmt: VariableSetStmt,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DropRoleStmt {
    pub roles: Vec<RoleSpec>,
    pub missing_ok: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateSeqStmt {
    pub sequence: RangeVar,
    pub options: Vec<DefElem>,
    pub for_identity: bool,
    pub if_not_exists: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterSeqStmt {
    pub sequence: RangeVar,
    pub options: Vec<DefElem>,
    pub for_identity: bool,
    pub missing_ok: bool,
}

/// CREATE AGGREGATE / OPERATOR / TYPE (base) / TEXT SEARCH ... / COLLATION.
#[derive(Clone, Debug, PartialEq)]
pub struct DefineStmt {
    pub kind: ObjectType,
    pub oldstyle: bool,
    pub defnames: Vec<String>,
    /// For aggregates: upstream's two-element list (arg list, number of
    /// direct args as Integer, or -1); None where upstream has NIL.
    pub args: Option<(Vec<FunctionParameter>, i32)>,
    pub definition: Vec<DefElem>,
    pub if_not_exists: bool,
    pub replace: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateDomainStmt {
    pub domainname: Vec<String>,
    pub type_name: TypeName,
    pub coll_clause: Option<CollateClause>,
    pub constraints: Vec<Constraint>,
}

pub const OPCLASS_ITEM_OPERATOR: i32 = 1;
pub const OPCLASS_ITEM_FUNCTION: i32 = 2;
pub const OPCLASS_ITEM_STORAGETYPE: i32 = 3;

#[derive(Clone, Debug, PartialEq)]
pub struct CreateOpClassStmt {
    pub opclassname: Vec<String>,
    pub opfamilyname: Vec<String>,
    pub amname: String,
    pub datatype: TypeName,
    pub items: Vec<CreateOpClassItem>,
    pub is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct CreateOpClassItem {
    pub itemtype: i32,
    pub name: Option<ObjectWithArgs>,
    pub number: i32,
    pub order_family: Vec<String>,
    pub class_args: Vec<TypeName>,
    pub storedtype: Option<TypeName>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateOpFamilyStmt {
    pub opfamilyname: Vec<String>,
    pub amname: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterOpFamilyStmt {
    pub opfamilyname: Vec<String>,
    pub amname: String,
    pub is_drop: bool,
    pub items: Vec<CreateOpClassItem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TruncateStmt {
    pub relations: Vec<RangeVar>,
    pub restart_seqs: bool,
    pub behavior: DropBehavior,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommentStmt {
    pub objtype: ObjectType,
    pub object: Node,
    /// None for `IS NULL`.
    pub comment: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SecLabelStmt {
    pub objtype: ObjectType,
    pub object: Node,
    pub provider: Option<String>,
    pub label: Option<String>,
}

pub const CURSOR_OPT_BINARY: i32 = 0x0001;
pub const CURSOR_OPT_SCROLL: i32 = 0x0002;
pub const CURSOR_OPT_NO_SCROLL: i32 = 0x0004;
pub const CURSOR_OPT_INSENSITIVE: i32 = 0x0008;
pub const CURSOR_OPT_ASENSITIVE: i32 = 0x0010;
pub const CURSOR_OPT_HOLD: i32 = 0x0020;
/// Plan for `cursor_tuple_fraction` of the rows (always added by DECLARE).
pub const CURSOR_OPT_FAST_PLAN: i32 = 0x0100;

#[derive(Clone, Debug, PartialEq)]
pub struct DeclareCursorStmt {
    pub portalname: String,
    pub options: i32,
    pub query: Box<Stmt>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClosePortalStmt {
    /// None for CLOSE ALL.
    pub portalname: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchDirection {
    Forward,
    Backward,
    Absolute,
    Relative,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchDirectionKeywords {
    None,
    Next,
    Prior,
    First,
    Last,
    Absolute,
    Relative,
    All,
    Forward,
    ForwardAll,
    Backward,
    BackwardAll,
}

/// upstream's FETCH_ALL (LONG_MAX).
pub const FETCH_ALL: i64 = i64::MAX;

#[derive(Clone, Debug, PartialEq)]
pub struct FetchStmt {
    pub direction: FetchDirection,
    pub how_many: i64,
    pub portalname: String,
    pub ismove: bool,
    pub direction_keyword: FetchDirectionKeywords,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct IndexStmt {
    pub idxname: Option<String>,
    pub relation: Option<RangeVar>,
    pub access_method: Option<String>,
    pub table_space: Option<String>,
    pub index_params: Vec<IndexElem>,
    pub index_including_params: Vec<IndexElem>,
    pub options: Vec<DefElem>,
    pub where_clause: Option<Node>,
    pub exclude_op_names: Vec<Vec<String>>,
    pub idxcomment: Option<String>,
    pub unique: bool,
    pub nulls_not_distinct: bool,
    pub primary: bool,
    pub isconstraint: bool,
    pub iswithoutoverlaps: bool,
    pub deferrable: bool,
    pub initdeferred: bool,
    pub transformed: bool,
    pub concurrent: bool,
    pub if_not_exists: bool,
    pub reset_default_tblspc: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StatsElem {
    pub name: Option<String>,
    pub expr: Option<Node>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateStatsStmt {
    pub defnames: Vec<String>,
    pub stat_types: Vec<String>,
    pub exprs: Vec<StatsElem>,
    pub relations: Vec<TableRef>,
    pub stxcomment: Option<String>,
    pub transformed: bool,
    pub if_not_exists: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterStatsStmt {
    pub defnames: Vec<String>,
    /// Integer, or None for DEFAULT.
    pub stxstattarget: Option<Node>,
    pub missing_ok: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateFunctionStmt {
    pub is_procedure: bool,
    pub replace: bool,
    pub funcname: Vec<String>,
    pub parameters: Vec<FunctionParameter>,
    pub return_type: Option<TypeName>,
    pub options: Vec<DefElem>,
    /// `Node::Stmt(Return)` for `RETURN expr`; for BEGIN ATOMIC, a
    /// `Node::List` holding one `Node::List` of `Node::Stmt`s.
    pub sql_body: Option<Node>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterFunctionStmt {
    pub objtype: ObjectType,
    pub func: ObjectWithArgs,
    pub actions: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DoStmt {
    pub args: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CallStmt {
    pub funccall: FuncCall,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RenameStmt {
    pub rename_type: ObjectType,
    pub relation_type: ObjectType,
    pub relation: Option<RangeVar>,
    pub object: Option<Node>,
    pub subname: Option<String>,
    pub newname: String,
    pub behavior: DropBehavior,
    pub missing_ok: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterObjectDependsStmt {
    pub object_type: ObjectType,
    pub relation: Option<RangeVar>,
    pub object: Option<Node>,
    pub extname: String,
    pub remove: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterObjectSchemaStmt {
    pub object_type: ObjectType,
    pub relation: Option<RangeVar>,
    pub object: Option<Node>,
    pub newschema: String,
    pub missing_ok: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterOwnerStmt {
    pub object_type: ObjectType,
    pub relation: Option<RangeVar>,
    pub object: Option<Node>,
    pub newowner: RoleSpec,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterOperatorStmt {
    pub opername: ObjectWithArgs,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterTypeStmt {
    pub type_name: Vec<String>,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CmdType {
    #[default]
    Unknown,
    Select,
    Update,
    Insert,
    Delete,
    Merge,
    Utility,
    Nothing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RuleStmt {
    pub relation: RangeVar,
    pub rulename: String,
    pub where_clause: Option<Node>,
    pub event: CmdType,
    pub instead: bool,
    /// Empty for NOTHING.
    pub actions: Vec<Stmt>,
    pub replace: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NotifyStmt {
    pub conditionname: String,
    pub payload: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ListenStmt {
    pub conditionname: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UnlistenStmt {
    /// None for `UNLISTEN *`.
    pub conditionname: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompositeTypeStmt {
    pub typevar: RangeVar,
    pub coldeflist: Vec<ColumnDef>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateEnumStmt {
    pub type_name: Vec<String>,
    pub vals: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateRangeStmt {
    pub type_name: Vec<String>,
    pub params: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterEnumStmt {
    pub type_name: Vec<String>,
    pub old_val: Option<String>,
    pub new_val: String,
    pub new_val_neighbor: Option<String>,
    pub new_val_is_after: bool,
    pub skip_if_new_val_exists: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ViewCheckOption {
    #[default]
    NoCheckOption,
    LocalCheckOption,
    CascadedCheckOption,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewStmt {
    pub view: RangeVar,
    pub aliases: Vec<String>,
    pub query: Box<Stmt>,
    pub replace: bool,
    pub options: Vec<DefElem>,
    pub with_check_option: ViewCheckOption,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoadStmt {
    pub filename: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreatedbStmt {
    pub dbname: String,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterDatabaseStmt {
    pub dbname: String,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterDatabaseRefreshCollStmt {
    pub dbname: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterDatabaseSetStmt {
    pub dbname: String,
    pub setstmt: VariableSetStmt,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DropdbStmt {
    pub dbname: String,
    pub missing_ok: bool,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterSystemStmt {
    pub setstmt: VariableSetStmt,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VacuumRelation {
    pub relation: RangeVar,
    pub va_cols: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VacuumStmt {
    pub options: Vec<DefElem>,
    pub rels: Vec<VacuumRelation>,
    pub is_vacuumcmd: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepackCommand {
    Cluster,
    Repack,
    VacuumFull,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RepackStmt {
    pub command: RepackCommand,
    pub relation: Option<VacuumRelation>,
    pub indexname: Option<String>,
    pub usingindex: bool,
    pub params: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExplainStmt {
    pub query: Box<Stmt>,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateTableAsStmt {
    pub query: Box<Stmt>,
    pub into: IntoClause,
    pub objtype: ObjectType,
    pub is_select_into: bool,
    pub if_not_exists: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RefreshMatViewStmt {
    pub concurrent: bool,
    pub skip_data: bool,
    pub relation: RangeVar,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CheckPointStmt {
    pub options: Vec<DefElem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscardMode {
    All,
    Plans,
    Sequences,
    Temp,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiscardStmt {
    pub target: DiscardMode,
}

/// lockdefs.h lock modes.
pub const ACCESS_SHARE_LOCK: i32 = 1;
pub const ROW_SHARE_LOCK: i32 = 2;
pub const ROW_EXCLUSIVE_LOCK: i32 = 3;
pub const SHARE_UPDATE_EXCLUSIVE_LOCK: i32 = 4;
pub const SHARE_LOCK: i32 = 5;
pub const SHARE_ROW_EXCLUSIVE_LOCK: i32 = 6;
pub const EXCLUSIVE_LOCK: i32 = 7;
pub const ACCESS_EXCLUSIVE_LOCK: i32 = 8;

#[derive(Clone, Debug, PartialEq)]
pub struct LockStmt {
    pub relations: Vec<RangeVar>,
    pub mode: i32,
    pub nowait: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConstraintsSetStmt {
    /// Empty for ALL.
    pub constraints: Vec<RangeVar>,
    pub deferred: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReindexObjectType {
    Index,
    Table,
    Schema,
    System,
    Database,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReindexStmt {
    pub kind: ReindexObjectType,
    pub relation: Option<RangeVar>,
    pub name: Option<String>,
    pub params: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateConversionStmt {
    pub conversion_name: Vec<String>,
    pub for_encoding_name: String,
    pub to_encoding_name: String,
    pub func_name: Vec<String>,
    pub def: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoercionContext {
    Implicit,
    Assignment,
    Plpgsql,
    Explicit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateCastStmt {
    pub sourcetype: TypeName,
    pub targettype: TypeName,
    pub func: Option<ObjectWithArgs>,
    pub context: CoercionContext,
    pub inout: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateTransformStmt {
    pub replace: bool,
    pub type_name: TypeName,
    pub lang: String,
    pub fromsql: Option<ObjectWithArgs>,
    pub tosql: Option<ObjectWithArgs>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PrepareStmt {
    pub name: String,
    pub argtypes: Vec<TypeName>,
    pub query: Box<Stmt>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExecuteStmt {
    pub name: String,
    pub params: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeallocateStmt {
    pub name: Option<String>,
    pub isall: bool,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DropOwnedStmt {
    pub roles: Vec<RoleSpec>,
    pub behavior: DropBehavior,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReassignOwnedStmt {
    pub roles: Vec<RoleSpec>,
    pub newrole: RoleSpec,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterTSDictionaryStmt {
    pub dictname: Vec<String>,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlterTSConfigType {
    AddMapping,
    AlterMappingForToken,
    ReplaceDict,
    ReplaceDictForToken,
    DropMapping,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterTSConfigurationStmt {
    pub kind: AlterTSConfigType,
    pub cfgname: Vec<String>,
    pub tokentype: Vec<String>,
    pub dicts: Vec<Vec<String>>,
    pub override_: bool,
    pub replace: bool,
    pub missing_ok: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PublicationTable {
    pub relation: RangeVar,
    pub where_clause: Option<Node>,
    pub columns: Vec<String>,
    pub except: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublicationObjSpecType {
    Table,
    ExceptTable,
    TablesInSchema,
    TablesInCurSchema,
    Continuation,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PublicationObjSpec {
    pub pubobjtype: PublicationObjSpecType,
    pub name: Option<String>,
    pub pubtable: Option<PublicationTable>,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublicationAllObjType {
    AllTables,
    AllSequences,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PublicationAllObjSpec {
    pub pubobjtype: PublicationAllObjType,
    pub except_tables: Vec<PublicationObjSpec>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreatePublicationStmt {
    pub pubname: String,
    pub options: Vec<DefElem>,
    pub pubobjects: Vec<PublicationObjSpec>,
    pub for_all_tables: bool,
    pub for_all_sequences: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlterPublicationAction {
    AddObjects,
    DropObjects,
    SetObjects,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterPublicationStmt {
    pub pubname: String,
    pub options: Vec<DefElem>,
    pub pubobjects: Vec<PublicationObjSpec>,
    pub action: AlterPublicationAction,
    pub for_all_tables: bool,
    pub for_all_sequences: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateSubscriptionStmt {
    pub subname: String,
    pub servername: Option<String>,
    pub conninfo: Option<String>,
    pub publication: Vec<String>,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlterSubscriptionType {
    Options,
    Server,
    Connection,
    SetPublication,
    AddPublication,
    DropPublication,
    RefreshPublication,
    RefreshSequences,
    Enabled,
    Skip,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterSubscriptionStmt {
    pub kind: AlterSubscriptionType,
    pub subname: String,
    pub servername: Option<String>,
    pub conninfo: Option<String>,
    pub publication: Vec<String>,
    pub options: Vec<DefElem>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DropSubscriptionStmt {
    pub subname: String,
    pub missing_ok: bool,
    pub behavior: DropBehavior,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WaitStmt {
    pub lsn_literal: String,
    pub options: Vec<DefElem>,
    pub lsn_location: Loc,
}

/// `RETURN expr` in an SQL-standard function body.
#[derive(Clone, Debug, PartialEq)]
pub struct ReturnStmt {
    pub returnval: Node,
}
