//! The compiled function: datums, expressions and the statement tree
//! (plpgsql.h). Datums and expressions live in arrays of the function and
//! are referred to by number (`dno`, [`ExprId`]).

use parser::RawParseMode;
use std::cell::RefCell;
use std::rc::Rc;
use storage::Oid;

pub type Dno = usize;
pub type ExprId = usize;

/// `PLpgSQL_type_type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TType {
    Scalar,
    Rec,
    Pseudo,
}

/// `PLpgSQL_type`.
#[derive(Clone, Debug)]
pub struct PlType {
    pub typname: String,
    pub typoid: Oid,
    pub ttype: TType,
    pub typlen: i16,
    pub typbyval: bool,
    pub typtype: u8,
    pub collation: Oid,
    pub typisarray: bool,
    pub atttypmod: i32,
}

/// A declared cursor's query (`cursor_explicit_*`).
#[derive(Clone, Debug)]
pub struct CursorDecl {
    pub query: ExprId,
    /// The row of its argument variables.
    pub argrow: Option<Dno>,
    pub options: i32,
}

/// `PLpgSQL_var`.
#[derive(Clone, Debug)]
pub struct Var {
    pub refname: String,
    pub lineno: i32,
    pub isconst: bool,
    pub notnull: bool,
    pub default_val: Option<ExprId>,
    pub datatype: PlType,
    pub cursor: Option<CursorDecl>,
}

/// `PLpgSQL_row`: a list of variables treated as one row (INTO lists,
/// OUT parameters, cursor arguments).
#[derive(Clone, Debug)]
pub struct Row {
    pub refname: String,
    pub lineno: i32,
    pub fieldnames: Vec<String>,
    pub varnos: Vec<Dno>,
}

/// `PLpgSQL_rec`: a composite variable (declared type or RECORD).
#[derive(Clone, Debug)]
pub struct Rec {
    pub refname: String,
    pub lineno: i32,
    pub isconst: bool,
    pub notnull: bool,
    pub default_val: Option<ExprId>,
    pub datatype: Option<PlType>,
    pub rectypeid: Oid,
}

/// `PLpgSQL_recfield`: `rec.field`.
#[derive(Clone, Debug)]
pub struct RecField {
    pub fieldname: String,
    pub recparentno: Dno,
}

/// `PLpgSQL_datum`.
#[derive(Clone, Debug)]
pub enum Datum {
    Var(Var),
    Row(Row),
    Rec(Rec),
    RecField(RecField),
}

impl Datum {
    pub fn refname(&self) -> &str {
        match self {
            Datum::Var(v) => &v.refname,
            Datum::Row(r) => &r.refname,
            Datum::Rec(r) => &r.refname,
            Datum::RecField(f) => &f.fieldname,
        }
    }

    pub fn is_row_or_rec(&self) -> bool {
        matches!(self, Datum::Row(_) | Datum::Rec(_))
    }
}

/// `PLpgSQL_nsitem_type` / label kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NsKind {
    Label(LabelType),
    Var,
    Rec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelType {
    Block,
    Loop,
    Other,
}

/// `PLpgSQL_nsitem`: one entry of the namespace chain.
#[derive(Clone, Debug)]
pub struct NsItem {
    pub kind: NsKind,
    pub itemno: Dno,
    pub name: String,
    pub prev: Option<usize>,
}

/// `#variable_conflict`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolve {
    Error,
    Variable,
    Column,
}

/// `PLpgSQL_expr`: SQL text plus its cached plan.
pub struct Expr {
    pub query: String,
    pub mode: RawParseMode,
    /// The namespace visible to it (`expr->ns`).
    pub ns: Option<usize>,
    /// The variable it is assigned to, if any.
    pub target_param: Option<Dno>,
    pub plan: RefCell<Option<Rc<crate::exec::CachedPlan>>>,
    /// A frame is evaluating it as a simple expression now
    /// (`expr_simple_in_use`): a recursive use goes through SPI.
    pub simple_in_use: std::cell::Cell<bool>,
}

/// `PLpgSQL_raise_option_type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RaiseOpt {
    Errcode,
    Message,
    Detail,
    Hint,
    Column,
    Constraint,
    Datatype,
    Table,
    Schema,
}

impl RaiseOpt {
    pub fn name(self) -> &'static str {
        match self {
            RaiseOpt::Errcode => "ERRCODE",
            RaiseOpt::Message => "MESSAGE",
            RaiseOpt::Detail => "DETAIL",
            RaiseOpt::Hint => "HINT",
            RaiseOpt::Column => "COLUMN",
            RaiseOpt::Constraint => "CONSTRAINT",
            RaiseOpt::Datatype => "DATATYPE",
            RaiseOpt::Table => "TABLE",
            RaiseOpt::Schema => "SCHEMA",
        }
    }
}

/// `PLpgSQL_getdiag_kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagKind {
    RowCount,
    RoutineOid,
    Context,
    ErrorContext,
    ErrorDetail,
    ErrorHint,
    ReturnedSqlstate,
    ColumnName,
    ConstraintName,
    DatatypeName,
    MessageText,
    TableName,
    SchemaName,
}

impl DiagKind {
    /// `plpgsql_getdiag_kindname`.
    pub fn name(self) -> &'static str {
        match self {
            DiagKind::RowCount => "ROW_COUNT",
            DiagKind::RoutineOid => "PG_ROUTINE_OID",
            DiagKind::Context => "PG_CONTEXT",
            DiagKind::ErrorContext => "PG_EXCEPTION_CONTEXT",
            DiagKind::ErrorDetail => "PG_EXCEPTION_DETAIL",
            DiagKind::ErrorHint => "PG_EXCEPTION_HINT",
            DiagKind::ReturnedSqlstate => "RETURNED_SQLSTATE",
            DiagKind::ColumnName => "COLUMN_NAME",
            DiagKind::ConstraintName => "CONSTRAINT_NAME",
            DiagKind::DatatypeName => "PG_DATATYPE_NAME",
            DiagKind::MessageText => "MESSAGE_TEXT",
            DiagKind::TableName => "TABLE_NAME",
            DiagKind::SchemaName => "SCHEMA_NAME",
        }
    }
}

/// An exception condition: an SQLSTATE (a whole class if it ends in
/// `000`) or OTHERS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Condition {
    Others,
    State([u8; 5]),
}

#[derive(Debug)]
pub struct Exception {
    pub lineno: i32,
    pub conditions: Vec<Condition>,
    pub action: Vec<Stmt>,
}

#[derive(Debug)]
pub struct ExceptionBlock {
    pub sqlstate_varno: Dno,
    pub sqlerrm_varno: Dno,
    pub exc_list: Vec<Exception>,
}

#[derive(Debug)]
pub struct Block {
    pub label: Option<String>,
    pub initvarnos: Vec<Dno>,
    pub body: Vec<Stmt>,
    pub exceptions: Option<ExceptionBlock>,
}

#[derive(Debug)]
pub struct CaseWhen {
    pub lineno: i32,
    pub expr: ExprId,
    pub stmts: Vec<Stmt>,
}

/// `FetchDirection`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchDir {
    Forward,
    Backward,
    Absolute,
    Relative,
}

pub const FETCH_ALL: i64 = i64::MAX;

#[derive(Debug)]
pub struct Fetch {
    pub target: Option<Dno>,
    pub curvar: Dno,
    pub direction: FetchDir,
    pub how_many: i64,
    pub expr: Option<ExprId>,
    pub is_move: bool,
    pub returns_multiple_rows: bool,
}

/// The loop variable of a query FOR loop: a record or a row of scalars.
pub type LoopVar = Dno;

/// `PLpgSQL_stmt` and its subtypes.
#[derive(Debug)]
pub enum StmtKind {
    Block(Block),
    Assign {
        varno: Dno,
        expr: ExprId,
    },
    If {
        cond: ExprId,
        then_body: Vec<Stmt>,
        elsifs: Vec<(i32, ExprId, Vec<Stmt>)>,
        else_body: Vec<Stmt>,
    },
    Case {
        t_expr: Option<ExprId>,
        t_varno: Dno,
        whens: Vec<CaseWhen>,
        /// `None`: no ELSE.
        else_stmts: Option<Vec<Stmt>>,
    },
    Loop {
        label: Option<String>,
        body: Vec<Stmt>,
    },
    While {
        label: Option<String>,
        cond: ExprId,
        body: Vec<Stmt>,
    },
    ForI {
        label: Option<String>,
        var: Dno,
        lower: ExprId,
        upper: ExprId,
        step: Option<ExprId>,
        reverse: bool,
        body: Vec<Stmt>,
    },
    ForS {
        label: Option<String>,
        var: LoopVar,
        query: ExprId,
        body: Vec<Stmt>,
    },
    ForC {
        label: Option<String>,
        var: LoopVar,
        curvar: Dno,
        argquery: Option<ExprId>,
        body: Vec<Stmt>,
    },
    DynForS {
        label: Option<String>,
        var: LoopVar,
        query: ExprId,
        params: Vec<ExprId>,
        body: Vec<Stmt>,
    },
    ForeachA {
        label: Option<String>,
        varno: Dno,
        slice: i32,
        expr: ExprId,
        body: Vec<Stmt>,
    },
    Exit {
        is_exit: bool,
        label: Option<String>,
        cond: Option<ExprId>,
    },
    Return {
        expr: Option<ExprId>,
        retvarno: Option<Dno>,
    },
    ReturnNext {
        expr: Option<ExprId>,
        retvarno: Option<Dno>,
    },
    ReturnQuery {
        query: Option<ExprId>,
        dynquery: Option<ExprId>,
        params: Vec<ExprId>,
    },
    Raise {
        /// elog level: `None` for RAISE with no level (ERROR).
        level: errors::Severity,
        condname: Option<String>,
        message: Option<String>,
        params: Vec<ExprId>,
        options: Vec<(RaiseOpt, ExprId)>,
    },
    Assert {
        cond: ExprId,
        message: Option<ExprId>,
    },
    ExecSql {
        sqlstmt: ExprId,
        into: bool,
        strict: bool,
        target: Option<Dno>,
    },
    DynExecute {
        query: ExprId,
        into: bool,
        strict: bool,
        target: Option<Dno>,
        params: Vec<ExprId>,
    },
    Perform {
        expr: ExprId,
    },
    Call {
        expr: ExprId,
        is_call: bool,
    },
    GetDiag {
        is_stacked: bool,
        items: Vec<(Dno, DiagKind)>,
    },
    Open {
        curvar: Dno,
        options: i32,
        argquery: Option<ExprId>,
        query: Option<ExprId>,
        dynquery: Option<ExprId>,
        params: Vec<ExprId>,
    },
    Fetch(Fetch),
    Close {
        curvar: Dno,
    },
    Commit {
        chain: bool,
    },
    Rollback {
        chain: bool,
    },
}

#[derive(Debug)]
pub struct Stmt {
    pub lineno: i32,
    pub kind: StmtKind,
}

impl Stmt {
    /// `plpgsql_stmt_typename`.
    pub fn typename(&self) -> &'static str {
        match &self.kind {
            StmtKind::Block(_) => "statement block",
            StmtKind::Assign { .. } => "assignment",
            StmtKind::If { .. } => "IF",
            StmtKind::Case { .. } => "CASE",
            StmtKind::Loop { .. } => "LOOP",
            StmtKind::While { .. } => "WHILE",
            StmtKind::ForI { .. } => "FOR with integer loop variable",
            StmtKind::ForS { .. } => "FOR over SELECT rows",
            StmtKind::ForC { .. } => "FOR over cursor",
            StmtKind::ForeachA { .. } => "FOREACH over array",
            StmtKind::Exit { is_exit: true, .. } => "EXIT",
            StmtKind::Exit { .. } => "CONTINUE",
            StmtKind::Return { .. } => "RETURN",
            StmtKind::ReturnNext { .. } => "RETURN NEXT",
            StmtKind::ReturnQuery { .. } => "RETURN QUERY",
            StmtKind::Raise { .. } => "RAISE",
            StmtKind::Assert { .. } => "ASSERT",
            StmtKind::ExecSql { .. } => "SQL statement",
            StmtKind::DynExecute { .. } => "EXECUTE",
            StmtKind::DynForS { .. } => "FOR over EXECUTE statement",
            StmtKind::GetDiag {
                is_stacked: true, ..
            } => "GET STACKED DIAGNOSTICS",
            StmtKind::GetDiag { .. } => "GET DIAGNOSTICS",
            StmtKind::Open { .. } => "OPEN",
            StmtKind::Fetch(f) if f.is_move => "MOVE",
            StmtKind::Fetch(_) => "FETCH",
            StmtKind::Close { .. } => "CLOSE",
            StmtKind::Perform { .. } => "PERFORM",
            StmtKind::Call { is_call: true, .. } => "CALL",
            StmtKind::Call { .. } => "DO",
            StmtKind::Commit { .. } => "COMMIT",
            StmtKind::Rollback { .. } => "ROLLBACK",
        }
    }
}

/// `PLpgSQL_function`.
#[derive(Debug)]
pub struct Function {
    pub fn_signature: String,
    pub fn_oid: Oid,
    pub fn_prokind: u8,
    pub fn_rettype: Oid,
    pub fn_retset: bool,
    pub fn_retistuple: bool,
    pub fn_readonly: bool,
    pub fn_input_collation: Oid,
    pub fn_argvarnos: Vec<Dno>,
    pub out_param_varno: Option<Dno>,
    pub found_varno: Dno,
    /// A trigger function's NEW, OLD and TG_ variables, in that order
    /// (`new_varno`, `old_varno`, then TG_NAME ... TG_ARGV).
    pub trig_varnos: Vec<Dno>,
    pub resolve_option: Resolve,
    pub print_strict_params: bool,
    pub datums: Vec<Datum>,
    pub exprs: Vec<Expr>,
    pub ns: Vec<NsItem>,
    pub action: Block,
    /// The line of the top block's BEGIN.
    pub action_lineno: i32,
}

/// `plpgsql_ns_lookup`: the item `name1[.name2[.name3]]` refers to from
/// namespace position `cur`, and how many names it used.
pub fn ns_lookup<'n>(
    ns: &'n [NsItem],
    mut cur: Option<usize>,
    localmode: bool,
    name1: &str,
    name2: Option<&str>,
    name3: Option<&str>,
) -> Option<(&'n NsItem, usize)> {
    while let Some(start) = cur {
        // This level: items back to (and then) its label.
        let mut i = start;
        while !matches!(ns[i].kind, NsKind::Label(_)) {
            let it = &ns[i];
            if it.name == name1 && (name2.is_none() || it.kind != NsKind::Var) {
                return Some((it, 1));
            }
            i = it.prev.expect("namespace starts with a label");
        }
        let label = &ns[i];
        if let Some(n2) = name2
            && label.name == name1
        {
            let mut j = start;
            while !matches!(ns[j].kind, NsKind::Label(_)) {
                let it = &ns[j];
                if it.name == n2 && (name3.is_none() || it.kind != NsKind::Var) {
                    return Some((it, 2));
                }
                j = it.prev.expect("namespace starts with a label");
            }
        }
        if localmode {
            break;
        }
        cur = label.prev;
    }
    None
}

/// `plpgsql_ns_lookup_label`.
pub fn ns_lookup_label<'n>(
    ns: &'n [NsItem],
    mut cur: Option<usize>,
    name: &str,
) -> Option<&'n NsItem> {
    while let Some(i) = cur {
        if matches!(ns[i].kind, NsKind::Label(_)) && ns[i].name == name {
            return Some(&ns[i]);
        }
        cur = ns[i].prev;
    }
    None
}

/// `plpgsql_ns_find_nearest_loop`.
pub fn ns_find_nearest_loop(ns: &[NsItem], mut cur: Option<usize>) -> Option<&NsItem> {
    while let Some(i) = cur {
        if ns[i].kind == NsKind::Label(LabelType::Loop) {
            return Some(&ns[i]);
        }
        cur = ns[i].prev;
    }
    None
}

impl std::fmt::Debug for Expr {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Expr")
            .field("query", &self.query)
            .finish_non_exhaustive()
    }
}
