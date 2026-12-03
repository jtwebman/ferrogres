//! a_expr / b_expr / c_expr, function calls, Typename, constants.
//!
//! a_expr and b_expr are parsed by precedence climbing over gram.y's
//! precedence table. Bison semantics, for a pending operator with rule
//! precedence `p` and a lookahead with token precedence `q`: shift if `q > p`,
//! reduce if `q < p`; on a tie, %left reduces, %right shifts and %nonassoc is
//! a syntax error at the lookahead. A right operand is therefore parsed with
//! `expr(p + 1)` (`expr(p)` for %right), and after a %nonassoc operator whose
//! rule ends in an operand we check the next token's level.

use super::select::Paren;
use super::*;

// Precedence levels, lowest first (gram.y's %left/%right/%nonassoc lines).
const P_OR: u8 = 3;
const P_AND: u8 = 4;
const P_NOT: u8 = 5; // %right
const P_IS: u8 = 6; // %nonassoc IS ISNULL NOTNULL
const P_CMP: u8 = 7; // %nonassoc < > = <= >= <>
const P_IN: u8 = 8; // %nonassoc BETWEEN IN LIKE ILIKE SIMILAR NOT_LA
const P_OP: u8 = 12; // %left Op OPERATOR
const P_ADD: u8 = 13;
const P_MUL: u8 = 14;
const P_EXP: u8 = 15;
const P_AT: u8 = 16;
const P_COLLATE: u8 = 17;
pub(crate) const P_UMINUS: u8 = 18; // %right
const P_TYPECAST: u8 = 21;

/// `INTERVAL_MASK` bits (utils/timestamp.h, field numbers from datetime.h).
const MONTH: i32 = 1 << 1;
const YEAR: i32 = 1 << 2;
const DAY: i32 = 1 << 3;
const HOUR: i32 = 1 << 10;
const MINUTE: i32 = 1 << 11;
const SECOND: i32 = 1 << 12;
const INTERVAL_FULL_RANGE: i32 = 0x7FFF;

/// What the outermost expression of a context may stop in front of, where
/// bison's state after the expression also allows another reading of a keyword.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Top {
    None,
    /// target_el: `a_expr BareColLabel` (e.g. `SELECT 1 AND FROM t` labels "and").
    Label,
    /// substr_list's `a_expr SIMILAR a_expr ESCAPE a_expr`.
    Substring,
}

/// Token precedence of `t` when it continues an expression (None: it can't).
fn infix_prec(t: T, b: bool) -> Option<u8> {
    Some(match t {
        T::Typecast => P_TYPECAST,
        T::Ch('+' | '-') => P_ADD,
        T::Ch('*' | '/' | '%') => P_MUL,
        T::Ch('^') => P_EXP,
        T::Ch('<' | '>' | '=') | T::LessEquals | T::GreaterEquals | T::NotEquals => P_CMP,
        T::Op | T::Kw(K::OPERATOR) => P_OP,
        T::Kw(K::IS) => P_IS,
        _ if b => return None,
        T::Kw(K::COLLATE) => P_COLLATE,
        T::Kw(K::AT) => P_AT,
        T::Kw(K::AND) => P_AND,
        T::Kw(K::OR) => P_OR,
        T::Kw(K::ISNULL | K::NOTNULL) => P_IS,
        T::Kw(K::LIKE | K::ILIKE | K::SIMILAR | K::BETWEEN | K::IN_P) | T::NotLa => P_IN,
        _ => return None,
    })
}

/// Can `t` start an a_expr (b_expr if `b`)?
pub(crate) fn starts_expr(t: T, b: bool) -> bool {
    match t {
        T::Ident
        | T::IConst(_)
        | T::FConst
        | T::SConst
        | T::BConst
        | T::XConst
        | T::Op
        | T::Param(_)
        | T::Ch('(' | '+' | '-') => true,
        T::NotLa => !b,
        T::Kw(k) => match k.category() {
            KeywordCategory::Reserved => match k {
                K::NOT | K::DEFAULT | K::UNIQUE => !b,
                K::CASE
                | K::CAST
                | K::ARRAY
                | K::TRUE_P
                | K::FALSE_P
                | K::NULL_P
                | K::CURRENT_DATE
                | K::CURRENT_TIME
                | K::CURRENT_TIMESTAMP
                | K::LOCALTIME
                | K::LOCALTIMESTAMP
                | K::CURRENT_ROLE
                | K::CURRENT_USER
                | K::SESSION_USER
                | K::USER
                | K::CURRENT_CATALOG
                | K::SYSTEM_USER => true,
                _ => false,
            },
            _ => true,
        },
        _ => false,
    }
}

/// Can `t` start a c_expr (an operand without prefix operators)?
pub(crate) fn starts_c_expr(t: T) -> bool {
    starts_expr(t, true)
        && !matches!(
            t,
            T::Ch('+' | '-') | T::Op | T::Kw(K::OPERATOR | K::NOT | K::DEFAULT | K::UNIQUE)
        )
}

fn all_op_text(t: &Token) -> Option<String> {
    Some(match &t.kind {
        TokenKind::Op(s) => s.clone(),
        TokenKind::Char(c @ ('+' | '-' | '*' | '/' | '%' | '^' | '<' | '>' | '=')) => c.to_string(),
        TokenKind::LessEquals => "<=".into(),
        TokenKind::GreaterEquals => ">=".into(),
        TokenKind::NotEquals => "<>".into(),
        _ => return None,
    })
}

pub(crate) fn system_name(name: &str) -> Vec<String> {
    vec!["pg_catalog".into(), name.into()]
}

/// SystemTypeName
pub(crate) fn system_type(name: &str, location: Loc) -> TypeName {
    TypeName {
        names: system_name(name),
        location,
        ..TypeName::default()
    }
}

pub(crate) fn a_const(val: Option<Value>, location: Loc) -> Node {
    Node::AConst(AConst { val, location })
}

/// makeIntConst
pub(crate) fn int_const(i: i32, location: Loc) -> Node {
    a_const(Some(Value::Integer(i)), location)
}

/// makeStringConst
pub(crate) fn string_const(s: String, location: Loc) -> Node {
    a_const(Some(Value::String(s)), location)
}

/// makeA_Expr / makeSimpleA_Expr
pub(crate) fn a_expr_node(
    kind: AExprKind,
    name: Vec<String>,
    lexpr: Option<Node>,
    rexpr: Option<Node>,
    location: Loc,
) -> Node {
    Node::AExpr(Box::new(AExpr {
        kind,
        name,
        lexpr,
        rexpr,
        rexpr_list_start: 0,
        rexpr_list_end: 0,
        location,
    }))
}

fn op(kind: AExprKind, name: &str, l: Option<Node>, r: Option<Node>, loc: Loc) -> Node {
    a_expr_node(kind, vec![name.into()], l, r, loc)
}

/// makeFuncCall
pub(crate) fn func_call(
    funcname: Vec<String>,
    args: Vec<Node>,
    funcformat: CoercionForm,
    location: Loc,
) -> FuncCall {
    FuncCall {
        funcname,
        args,
        agg_order: Vec::new(),
        agg_filter: None,
        over: None,
        ignore_nulls: NO_NULLTREATMENT,
        agg_within_group: false,
        agg_star: false,
        agg_distinct: false,
        func_variadic: false,
        funcformat,
        location,
    }
}

fn sys_func(name: &str, args: Vec<Node>, format: CoercionForm, loc: Loc) -> Node {
    Node::FuncCall(Box::new(func_call(system_name(name), args, format, loc)))
}

/// makeTypeCast
pub(crate) fn type_cast(arg: Node, type_name: TypeName, location: Loc) -> Node {
    Node::TypeCast(Box::new(TypeCast {
        arg,
        type_name,
        location,
    }))
}

pub(crate) fn sublink(
    sub_link_type: SubLinkType,
    testexpr: Option<Node>,
    oper_name: Vec<String>,
    subselect: SelectStmt,
    location: Loc,
) -> Node {
    Node::SubLink(Box::new(SubLink {
        sub_link_type,
        testexpr,
        oper_name,
        subselect,
        location,
    }))
}

/// makeNotExpr
fn not_expr(e: Node, location: Loc) -> Node {
    Node::BoolExpr(BoolExpr {
        boolop: BoolExprType::Not,
        args: vec![e],
        location,
    })
}

/// makeAndExpr / makeOrExpr: flatten `a AND b AND c` into one BoolExpr.
fn bool_expr(boolop: BoolExprType, l: Node, r: Node, location: Loc) -> Node {
    match l {
        Node::BoolExpr(mut b) if b.boolop == boolop => {
            b.args.push(r);
            Node::BoolExpr(b)
        }
        l => Node::BoolExpr(BoolExpr {
            boolop,
            args: vec![l, r],
            location,
        }),
    }
}

/// doNegate: fold `-` into a numeric constant; the constant takes the sign's location.
pub(crate) fn do_negate(n: Node, location: Loc) -> Node {
    match n {
        Node::AConst(mut c) => {
            c.location = location;
            match &mut c.val {
                Some(Value::Integer(i)) => *i = i.wrapping_neg(),
                Some(Value::Float(f)) => negate_float(f),
                _ => return op(AExprKind::Op, "-", None, Some(Node::AConst(c)), location),
            }
            Node::AConst(c)
        }
        n => op(AExprKind::Op, "-", None, Some(n), location),
    }
}

/// doNegateFloat
pub(crate) fn negate_float(f: &mut String) {
    let s = f.strip_prefix('+').unwrap_or(f);
    *f = match s.strip_prefix('-') {
        Some(rest) => rest.to_owned(),
        None => format!("-{s}"),
    };
}

/// makeStringConstCast: `type 'literal'`.
fn string_const_cast(s: String, location: Loc, t: TypeName) -> Node {
    type_cast(string_const(s, location), t, -1)
}

/// gram.y's @1 for an expression: its first token if known, else exprLocation.
fn lhs_start(lhs: &Node, start: Loc) -> Loc {
    if start >= 0 { start } else { lhs.location() }
}

fn interval_mask(mask: i32, loc: Loc) -> Node {
    int_const(mask, loc)
}

impl Parser<'_, '_> {
    pub(crate) fn a_expr(&mut self) -> Result<Node> {
        self.expr(0, false)
    }

    pub(crate) fn b_expr(&mut self) -> Result<Node> {
        self.expr(0, true)
    }

    /// An a_expr that may stop where `top` allows another reading.
    pub(crate) fn a_expr_top(&mut self, top: Top) -> Result<Node> {
        let start = self.loc()?;
        let lhs = self.prefix_expr(false)?;
        self.expr_rest_at(lhs, 0, false, top, start)
    }

    /// An expression whose operators all bind tighter than `min` (b_expr if `b`).
    fn expr(&mut self, min: u8, b: bool) -> Result<Node> {
        let start = self.loc()?;
        let lhs = self.prefix_expr(b)?;
        self.expr_rest_at(lhs, min, b, Top::None, start)
    }

    /// Prefix operators, else c_expr.
    fn prefix_expr(&mut self, b: bool) -> Result<Node> {
        // stock's bison stack is bounded (YYMAXDEPTH); our descent recurses
        errors::check_stack_depth()?;
        match self.tok()? {
            T::Ch('+') => {
                let loc = self.skip()?;
                let e = self.expr(P_UMINUS, b)?;
                Ok(op(AExprKind::Op, "+", None, Some(e), loc))
            }
            T::Ch('-') => {
                let loc = self.skip()?;
                let e = self.expr(P_UMINUS, b)?;
                Ok(do_negate(e, loc))
            }
            T::Op => self.prefix_qual_op(b),
            T::Kw(K::OPERATOR) if self.tok_n(1)? == T::Ch('(') => self.prefix_qual_op(b),
            T::Kw(K::NOT) | T::NotLa if !b => {
                let loc = self.skip()?;
                let e = self.expr(P_NOT, false)?;
                Ok(not_expr(e, loc))
            }
            T::Kw(K::UNIQUE) if !b => {
                let loc = self.skip()?;
                self.opt_unique_null_treatment()?;
                self.select_with_parens()?;
                Err(errors::error!(
                    errors::sqlstate::FEATURE_NOT_SUPPORTED,
                    "UNIQUE predicate is not yet implemented"
                )
                .position(self.pos(loc)))
            }
            T::Kw(K::DEFAULT) if !b => {
                let location = self.skip()?;
                Ok(Node::SetToDefault(SetToDefault { location }))
            }
            _ if !b => {
                let start = self.loc()?;
                let e = self.c_expr()?;
                self.opt_overlaps(e, start)
            }
            _ => self.c_expr(),
        }
    }

    /// `qual_Op a_expr %prec Op`
    fn prefix_qual_op(&mut self, b: bool) -> Result<Node> {
        let loc = self.loc()?;
        let name = self.qual_op()?;
        let e = self.expr(P_OP + 1, b)?;
        Ok(a_expr_node(AExprKind::Op, name, None, Some(e), loc))
    }

    /// qual_Op / qual_all_Op: Op (or MathOp) | OPERATOR '(' any_operator ')'
    pub(crate) fn qual_op(&mut self) -> Result<Vec<String>> {
        if self.eat_kw(K::OPERATOR)? {
            self.expect(T::Ch('('))?;
            let name = self.any_operator()?;
            self.expect(T::Ch(')'))?;
            return Ok(name);
        }
        self.fill(0)?;
        match all_op_text(&self.buf[0]) {
            Some(s) => {
                self.next()?;
                Ok(vec![s])
            }
            None => self.syntax_error(),
        }
    }

    /// any_operator: all_Op | ColId '.' any_operator
    pub(crate) fn any_operator(&mut self) -> Result<Vec<String>> {
        let mut names = Vec::new();
        loop {
            self.fill(0)?;
            if let Some(s) = all_op_text(&self.buf[0]) {
                self.next()?;
                names.push(s);
                return Ok(names);
            }
            names.push(self.col_id()?);
            self.expect(T::Ch('.'))?;
        }
    }

    /// The operator-precedence loop: extend `lhs` with operators that bind
    /// at least as tight as `min`.
    fn expr_rest(&mut self, lhs: Node, min: u8, b: bool, top: Top) -> Result<Node> {
        let start = lhs.location();
        self.expr_rest_at(lhs, min, b, top, start)
    }

    /// [`Self::expr_rest`] with the location of the expression's first token (gram.y's @1).
    fn expr_rest_at(
        &mut self,
        mut lhs: Node,
        min: u8,
        b: bool,
        top: Top,
        start: Loc,
    ) -> Result<Node> {
        loop {
            let t = self.tok()?;
            let Some(p) = infix_prec(t, b) else {
                return Ok(lhs);
            };
            if p < min {
                return Ok(lhs);
            }
            match top {
                Top::Label if is_bare_col_label(t) && !self.continues_infix(t)? => return Ok(lhs),
                Top::Substring if t == T::Kw(K::SIMILAR) && self.tok_n(1)? != T::Kw(K::TO) => {
                    return Ok(lhs);
                }
                _ => {}
            }
            self.expr_start = start;
            lhs = self.infix(lhs, t, p, b)?;
        }
    }

    /// For a keyword that is both an infix operator and a bare label: does the
    /// token after it continue the operator? (Bison shifts the keyword into a
    /// state holding both readings and decides on the next token.)
    fn continues_infix(&mut self, t: T) -> Result<bool> {
        let n = self.tok_n(1)?;
        Ok(match t {
            T::Kw(K::AND | K::OR) => starts_expr(n, false),
            T::Kw(K::LIKE | K::ILIKE) => {
                starts_expr(n, false) || matches!(n, T::Kw(K::ANY | K::SOME | K::ALL))
            }
            T::Kw(K::IS) => matches!(
                n,
                T::Kw(
                    K::NOT
                        | K::NULL_P
                        | K::TRUE_P
                        | K::FALSE_P
                        | K::UNKNOWN
                        | K::DISTINCT
                        | K::DOCUMENT_P
                        | K::NORMALIZED
                        | K::NFC
                        | K::NFD
                        | K::NFKC
                        | K::NFKD
                        | K::JSON
                )
            ),
            T::Kw(K::BETWEEN) => {
                matches!(n, T::Kw(K::SYMMETRIC | K::ASYMMETRIC)) || starts_expr(n, true)
            }
            T::Kw(K::IN_P | K::OPERATOR) => n == T::Ch('('),
            T::Kw(K::SIMILAR) => n == T::Kw(K::TO),
            T::Kw(K::AT) => matches!(n, T::Kw(K::TIME | K::LOCAL)),
            T::Kw(K::COLLATE) => is_col_id(n),
            _ => true,
        })
    }

    /// Error if the next token has the same %nonassoc level `p`.
    fn nonassoc(&mut self, p: u8, b: bool) -> Result<()> {
        if infix_prec(self.tok()?, b) == Some(p) {
            return self.syntax_error();
        }
        Ok(())
    }

    fn infix(&mut self, lhs: Node, t: T, p: u8, b: bool) -> Result<Node> {
        match t {
            T::Typecast => {
                let loc = self.skip()?;
                let tn = self.typename()?;
                Ok(type_cast(lhs, tn, loc))
            }
            T::Kw(K::COLLATE) => {
                let location = self.skip()?;
                let collname = self.any_name()?;
                Ok(Node::CollateClause(Box::new(CollateClause {
                    arg: Some(lhs),
                    collname,
                    location,
                })))
            }
            T::Kw(K::AT) => {
                let loc = self.skip()?;
                if self.eat_kw(K::LOCAL)? {
                    return Ok(sys_func("timezone", vec![lhs], CoercionForm::SqlSyntax, -1));
                }
                self.expect_kw(K::TIME)?;
                self.expect_kw(K::ZONE)?;
                let zone = self.expr(P_AT + 1, false)?;
                Ok(sys_func(
                    "timezone",
                    vec![zone, lhs],
                    CoercionForm::SqlSyntax,
                    loc,
                ))
            }
            T::Kw(K::AND) => {
                let loc = self.skip()?;
                let r = self.expr(P_AND + 1, false)?;
                Ok(bool_expr(BoolExprType::And, lhs, r, loc))
            }
            T::Kw(K::OR) => {
                let loc = self.skip()?;
                let r = self.expr(P_OR + 1, false)?;
                Ok(bool_expr(BoolExprType::Or, lhs, r, loc))
            }
            T::Kw(K::IS) => self.is_expr(lhs, b),
            T::Kw(k @ (K::ISNULL | K::NOTNULL)) => {
                let location = self.skip()?;
                let nulltesttype = if k == K::ISNULL {
                    NullTestType::IsNull
                } else {
                    NullTestType::IsNotNull
                };
                Ok(Node::NullTest(Box::new(NullTest {
                    arg: lhs,
                    nulltesttype,
                    location,
                })))
            }
            T::NotLa => {
                let loc = self.skip()?;
                self.pattern_expr(lhs, true, loc)
            }
            T::Kw(K::LIKE | K::ILIKE | K::SIMILAR | K::BETWEEN | K::IN_P) => {
                let loc = self.loc()?;
                self.pattern_expr(lhs, false, loc)
            }
            _ => {
                // MathOp, Op, OPERATOR(...)
                let loc = self.loc()?;
                let name = self.qual_op()?;
                if !b && matches!(self.tok()?, T::Kw(K::ANY | K::SOME | K::ALL)) {
                    return self.subquery_op(lhs, name, loc);
                }
                let min = p + 1;
                let r = self.expr(min, b)?;
                let n = a_expr_node(AExprKind::Op, name, Some(lhs), Some(r), loc);
                if p == P_CMP {
                    self.nonassoc(P_CMP, b)?;
                }
                Ok(n)
            }
        }
    }

    /// `a_expr IS ...` (b_expr: only [NOT] DISTINCT FROM).
    fn is_expr(&mut self, lhs: Node, b: bool) -> Result<Node> {
        let location = self.skip()?;
        let not = self.eat_kw(K::NOT)?;
        match self.tok()? {
            T::Kw(K::NULL_P) if !b => {
                self.skip()?;
                let nulltesttype = if not {
                    NullTestType::IsNotNull
                } else {
                    NullTestType::IsNull
                };
                Ok(Node::NullTest(Box::new(NullTest {
                    arg: lhs,
                    nulltesttype,
                    location,
                })))
            }
            T::Kw(k @ (K::TRUE_P | K::FALSE_P | K::UNKNOWN)) if !b => {
                self.skip()?;
                let booltesttype = match (k, not) {
                    (K::TRUE_P, false) => BoolTestType::IsTrue,
                    (K::TRUE_P, true) => BoolTestType::IsNotTrue,
                    (K::FALSE_P, false) => BoolTestType::IsFalse,
                    (K::FALSE_P, true) => BoolTestType::IsNotFalse,
                    (_, false) => BoolTestType::IsUnknown,
                    (_, true) => BoolTestType::IsNotUnknown,
                };
                Ok(Node::BooleanTest(Box::new(BooleanTest {
                    arg: lhs,
                    booltesttype,
                    location,
                })))
            }
            T::Kw(K::DISTINCT) => {
                self.skip()?;
                self.expect_kw(K::FROM)?;
                let r = self.expr(P_IS + 1, b)?;
                let kind = if not {
                    AExprKind::NotDistinct
                } else {
                    AExprKind::Distinct
                };
                self.nonassoc(P_IS, b)?;
                Ok(op(kind, "=", Some(lhs), Some(r), location))
            }
            T::Kw(K::DOCUMENT_P) => {
                self.skip()?;
                let x = Node::XmlExpr(Box::new(XmlExpr {
                    op: XmlExprOp::Document,
                    name: None,
                    named_args: Vec::new(),
                    args: vec![lhs],
                    xmloption: XmlOptionType::Document,
                    indent: false,
                    location,
                }));
                Ok(if not { not_expr(x, location) } else { x })
            }
            T::Kw(k @ (K::NORMALIZED | K::NFC | K::NFD | K::NFKC | K::NFKD)) if !b => {
                let floc = self.skip()?;
                let mut args = vec![lhs];
                if k != K::NORMALIZED {
                    self.expect_kw(K::NORMALIZED)?;
                    args.push(string_const(k.text().to_uppercase(), floc));
                }
                let f = sys_func("is_normalized", args, CoercionForm::SqlSyntax, location);
                Ok(if not { not_expr(f, location) } else { f })
            }
            T::Kw(K::JSON) if !b => {
                self.skip()?;
                let item_type = match self.tok()? {
                    T::Kw(K::VALUE_P) => Some(JsonValueType::Any),
                    T::Kw(K::ARRAY) => Some(JsonValueType::Array),
                    T::Kw(K::OBJECT_P) => Some(JsonValueType::Object),
                    T::Kw(K::SCALAR) => Some(JsonValueType::Scalar),
                    _ => None,
                };
                if item_type.is_some() {
                    self.skip()?;
                }
                let unique_keys = match self.tok()? {
                    T::Kw(k @ (K::WITH | K::WITHOUT)) => {
                        self.skip()?;
                        self.expect_kw(K::UNIQUE)?;
                        self.eat_kw(K::KEYS)?;
                        k == K::WITH
                    }
                    _ => false,
                };
                let start = lhs_start(&lhs, self.expr_start);
                let p = Node::JsonIsPredicate(Box::new(JsonIsPredicate {
                    expr: lhs,
                    format: JsonFormat {
                        format_type: JsonFormatType::Default,
                        encoding: JsonEncoding::Default,
                        location: -1,
                    },
                    item_type: item_type.unwrap_or(JsonValueType::Any),
                    unique_keys,
                    location: start,
                }));
                Ok(if not { not_expr(p, start) } else { p })
            }
            _ => self.syntax_error(),
        }
    }

    /// [NOT] LIKE / ILIKE / SIMILAR TO / BETWEEN / IN. `loc` is the operator's
    /// first token (NOT_LA for the negated forms).
    fn pattern_expr(&mut self, lhs: Node, not: bool, loc: Loc) -> Result<Node> {
        let T::Kw(k) = self.tok()? else {
            return self.syntax_error();
        };
        self.skip()?;
        match k {
            K::LIKE | K::ILIKE => {
                let (kind, name) = match (k, not) {
                    (K::LIKE, false) => (AExprKind::Like, "~~"),
                    (K::LIKE, true) => (AExprKind::Like, "!~~"),
                    (_, false) => (AExprKind::Ilike, "~~*"),
                    (_, true) => (AExprKind::Ilike, "!~~*"),
                };
                if matches!(self.tok()?, T::Kw(K::ANY | K::SOME | K::ALL)) {
                    return self.subquery_op(lhs, vec![name.into()], loc);
                }
                let mut r = self.expr(P_IN + 1, false)?;
                if self.eat_kw(K::ESCAPE)? {
                    let esc = self.expr(P_IN + 1, false)?;
                    r = sys_func("like_escape", vec![r, esc], CoercionForm::ExplicitCall, loc);
                }
                self.nonassoc(P_IN, false)?;
                Ok(op(kind, name, Some(lhs), Some(r), loc))
            }
            K::SIMILAR => {
                self.expect_kw(K::TO)?;
                let mut args = vec![self.expr(P_IN + 1, false)?];
                if self.eat_kw(K::ESCAPE)? {
                    args.push(self.expr(P_IN + 1, false)?);
                }
                let r = sys_func("similar_to_escape", args, CoercionForm::ExplicitCall, loc);
                self.nonassoc(P_IN, false)?;
                let name = if not { "!~" } else { "~" };
                Ok(op(AExprKind::Similar, name, Some(lhs), Some(r), loc))
            }
            K::BETWEEN => {
                let sym = self.eat_kw(K::SYMMETRIC)?;
                if !sym {
                    self.eat_kw(K::ASYMMETRIC)?;
                }
                let lower = self.b_expr()?;
                self.expect_kw(K::AND)?;
                let upper = self.expr(P_IN + 1, false)?;
                self.nonassoc(P_IN, false)?;
                let (kind, name) = match (not, sym) {
                    (false, false) => (AExprKind::Between, "BETWEEN"),
                    (true, false) => (AExprKind::NotBetween, "NOT BETWEEN"),
                    (false, true) => (AExprKind::BetweenSym, "BETWEEN SYMMETRIC"),
                    (true, true) => (AExprKind::NotBetweenSym, "NOT BETWEEN SYMMETRIC"),
                };
                let bounds = Node::List(vec![lower, upper]);
                Ok(op(kind, name, Some(lhs), Some(bounds), loc))
            }
            K::IN_P => {
                if self.tok()? != T::Ch('(') {
                    return self.syntax_error();
                }
                match self.paren(true)? {
                    Paren::Select(s, _) => {
                        let n = sublink(SubLinkType::Any, Some(lhs), Vec::new(), s, loc);
                        Ok(if not { not_expr(n, loc) } else { n })
                    }
                    Paren::Exprs(list, start, end) => {
                        let name = if not { "<>" } else { "=" };
                        let mut n = op(AExprKind::In, name, Some(lhs), Some(Node::List(list)), loc);
                        if let Node::AExpr(a) = &mut n {
                            a.rexpr_list_start = start;
                            a.rexpr_list_end = end;
                        }
                        Ok(n)
                    }
                }
            }
            _ => self.syntax_error(),
        }
    }

    /// `a_expr subquery_Op sub_type select_with_parens | '(' a_expr ')'`
    fn subquery_op(&mut self, lhs: Node, name: Vec<String>, loc: Loc) -> Result<Node> {
        let all = self.next()?.kind == TokenKind::Keyword(K::ALL);
        if self.tok()? != T::Ch('(') {
            return self.syntax_error();
        }
        Ok(match self.paren(false)? {
            Paren::Select(s, _) => {
                let t = if all {
                    SubLinkType::All
                } else {
                    SubLinkType::Any
                };
                sublink(t, Some(lhs), name, s, loc)
            }
            Paren::Exprs(mut v, _, _) => {
                let kind = if all {
                    AExprKind::OpAll
                } else {
                    AExprKind::OpAny
                };
                a_expr_node(kind, name, Some(lhs), v.pop(), loc)
            }
        })
    }

    /// c_expr: everything that isn't an operator expression.
    pub(crate) fn c_expr(&mut self) -> Result<Node> {
        let t = self.tok()?;
        match t {
            T::Param(number) => {
                let location = self.skip()?;
                self.opt_indirection_on(Node::ParamRef(ParamRef { number, location }))
            }
            T::IConst(i) => Ok(int_const(i, self.skip()?)),
            T::FConst | T::SConst | T::BConst | T::XConst => {
                let tok = self.next()?;
                let loc = tok.start as Loc;
                let s = sconst_text(tok);
                let v = match t {
                    T::FConst => Value::Float(s),
                    T::SConst => Value::String(s),
                    _ => Value::BitString(s),
                };
                Ok(a_const(Some(v), loc))
            }
            T::Kw(k @ (K::TRUE_P | K::FALSE_P)) => {
                let loc = self.skip()?;
                Ok(a_const(Some(Value::Boolean(k == K::TRUE_P)), loc))
            }
            T::Kw(K::NULL_P) => Ok(a_const(None, self.skip()?)),
            T::Ch('(') => match self.paren(true)? {
                Paren::Select(s, loc) => {
                    let n = sublink(SubLinkType::Expr, None, Vec::new(), s, loc);
                    self.opt_indirection_on(n)
                }
                Paren::Exprs(v, lp, _) => self.paren_expr(v, lp),
            },
            T::Kw(K::CASE) => self.case_expr(),
            T::Kw(K::ARRAY) => {
                let loc = self.skip()?;
                match self.tok()? {
                    T::Ch('(') => {
                        let s = self.select_with_parens()?;
                        Ok(sublink(SubLinkType::Array, None, Vec::new(), s, loc))
                    }
                    T::Ch('[') => {
                        let mut a = self.array_expr()?;
                        a.location = loc;
                        Ok(Node::AArrayExpr(a))
                    }
                    _ => self.syntax_error(),
                }
            }
            T::Kw(K::EXISTS) if self.tok_n(1)? == T::Ch('(') => {
                let loc = self.skip()?;
                let s = self.select_with_parens()?;
                Ok(sublink(SubLinkType::Exists, None, Vec::new(), s, loc))
            }
            T::Kw(K::ROW) if self.tok_n(1)? == T::Ch('(') => {
                let location = self.skip()?;
                self.skip()?;
                let args = if self.tok()? == T::Ch(')') {
                    Vec::new()
                } else {
                    self.expr_list()?
                };
                self.expect(T::Ch(')'))?;
                Ok(Node::RowExpr(RowExpr {
                    args,
                    row_format: CoercionForm::ExplicitCall,
                    location,
                }))
            }
            T::Kw(k) if self.common_subexpr_start(k)? => self.func_expr_common_subexpr(),
            T::Kw(K::JSON_OBJECTAGG | K::JSON_ARRAYAGG) if self.tok_n(1)? == T::Ch('(') => {
                self.json_aggregate_expr()
            }
            T::Kw(k) if self.const_typename_start(k)? => self.const_typename_literal(),
            _ if is_col_id(t) || is_type_function_name(t) => self.name_expr(),
            _ => self.syntax_error(),
        }
    }

    /// `'(' a_expr ')' opt_indirection`, or an implicit row `(a, b, ...)`.
    pub(crate) fn paren_expr(&mut self, mut v: Vec<Node>, lp: Loc) -> Result<Node> {
        if v.len() == 1 {
            let e = v.pop().expect("one");
            self.opt_indirection_on(e)
        } else {
            Ok(Node::RowExpr(RowExpr {
                args: v,
                row_format: CoercionForm::ImplicitCast,
                location: lp,
            }))
        }
    }

    /// The continuation of an expression whose leading c_expr was parsed already.
    pub(crate) fn a_expr_from(&mut self, lhs: Node) -> Result<Node> {
        self.expr_rest(lhs, 0, false, Top::None)
    }

    /// Like [`Self::a_expr_from`], but only operators binding at least as tight as `min`.
    pub(crate) fn a_expr_from_min(&mut self, lhs: Node, min: u8) -> Result<Node> {
        self.expr_rest(lhs, min, false, Top::None)
    }

    /// expr_list: a_expr (',' a_expr)*
    pub(crate) fn expr_list(&mut self) -> Result<Vec<Node>> {
        let mut v = vec![self.a_expr()?];
        while self.eat(T::Ch(','))? {
            v.push(self.a_expr()?);
        }
        Ok(v)
    }

    /// case_expr
    fn case_expr(&mut self) -> Result<Node> {
        let location = self.skip()?;
        let arg = if self.tok()? == T::Kw(K::WHEN) {
            None
        } else {
            Some(self.a_expr()?)
        };
        let mut args = Vec::new();
        loop {
            let location = self.expect_kw(K::WHEN)?;
            let expr = self.a_expr()?;
            self.expect_kw(K::THEN)?;
            let result = self.a_expr()?;
            args.push(CaseWhen {
                expr,
                result,
                location,
            });
            if self.tok()? != T::Kw(K::WHEN) {
                break;
            }
        }
        let defresult = if self.eat_kw(K::ELSE)? {
            Some(self.a_expr()?)
        } else {
            None
        };
        self.expect_kw(K::END_P)?;
        Ok(Node::CaseExpr(Box::new(CaseExpr {
            arg,
            args,
            defresult,
            location,
        })))
    }

    /// array_expr: '[' expr_list | array_expr_list | <empty> ']'
    fn array_expr(&mut self) -> Result<AArrayExpr> {
        let list_start = self.expect(T::Ch('['))?;
        let elements = match self.tok()? {
            T::Ch(']') => Vec::new(),
            T::Ch('[') => {
                let mut v = vec![Node::AArrayExpr(self.array_expr()?)];
                while self.eat(T::Ch(','))? {
                    v.push(Node::AArrayExpr(self.array_expr()?));
                }
                v
            }
            _ => self.expr_list()?,
        };
        let list_end = self.expect(T::Ch(']'))?;
        Ok(AArrayExpr {
            elements,
            list_start,
            list_end,
            location: list_start,
        })
    }

    // ---- indirection, column references, function names ----

    /// indirection: ('.' attr_name | '.' '*' | '[' ... ']')+
    pub(crate) fn indirection(&mut self) -> Result<Vec<IndirectionEl>> {
        let mut v = Vec::new();
        loop {
            match self.tok()? {
                T::Ch('.') => {
                    self.skip()?;
                    if self.eat(T::Ch('*'))? {
                        v.push(IndirectionEl::AStar);
                    } else {
                        v.push(IndirectionEl::String(self.col_label()?));
                    }
                }
                T::Ch('[') => {
                    self.skip()?;
                    let lidx = if self.tok()? == T::Ch(':') {
                        None
                    } else {
                        Some(self.a_expr()?)
                    };
                    let ind = if self.eat(T::Ch(':'))? {
                        let uidx = if self.tok()? == T::Ch(']') {
                            None
                        } else {
                            Some(self.a_expr()?)
                        };
                        AIndices {
                            is_slice: true,
                            lidx,
                            uidx,
                        }
                    } else {
                        AIndices {
                            is_slice: false,
                            lidx: None,
                            uidx: lidx,
                        }
                    };
                    self.expect(T::Ch(']'))?;
                    v.push(IndirectionEl::AIndices(Box::new(ind)));
                }
                _ => return Ok(v),
            }
        }
    }

    fn opt_indirection(&mut self) -> Result<Vec<IndirectionEl>> {
        if matches!(self.tok()?, T::Ch('.' | '[')) {
            self.indirection()
        } else {
            Ok(Vec::new())
        }
    }

    /// check_indirection: `*` only at the end.
    pub(crate) fn check_indirection(&self, ind: &[IndirectionEl]) -> Result<()> {
        if let Some(i) = ind.iter().position(|e| *e == IndirectionEl::AStar)
            && i + 1 < ind.len()
        {
            return Err(self.yyerror("improper use of \"*\""));
        }
        Ok(())
    }

    /// `opt_indirection` after a c_expr: wrap in A_Indirection if present.
    fn opt_indirection_on(&mut self, arg: Node) -> Result<Node> {
        let indirection = self.opt_indirection()?;
        if indirection.is_empty() {
            return Ok(arg);
        }
        self.check_indirection(&indirection)?;
        Ok(Node::AIndirection(Box::new(AIndirection {
            arg,
            indirection,
        })))
    }

    /// `ColId opt_indirection` for INSERT/UPDATE targets.
    pub(crate) fn target_column(&mut self) -> Result<ResTarget> {
        let (name, location) = self.col_id_loc()?;
        let indirection = self.opt_indirection()?;
        self.check_indirection(&indirection)?;
        Ok(ResTarget {
            name: Some(name),
            indirection,
            val: None,
            location,
        })
    }

    /// makeColumnRef: leading field selections go into `fields`, the rest
    /// (from the first subscript on) into an A_Indirection.
    fn column_ref(&self, name: String, ind: Vec<IndirectionEl>, location: Loc) -> Result<Node> {
        let field = |e: IndirectionEl| match e {
            IndirectionEl::AStar => ColumnField::AStar,
            IndirectionEl::String(s) => ColumnField::String(s),
            IndirectionEl::AIndices(_) => unreachable!("split off before"),
        };
        for (i, e) in ind.iter().enumerate() {
            match e {
                IndirectionEl::AIndices(_) => {
                    let mut fields = vec![ColumnField::String(name)];
                    let mut ind = ind;
                    let rest = ind.split_off(i);
                    self.check_indirection(&rest)?;
                    fields.extend(ind.into_iter().map(field));
                    let arg = Node::ColumnRef(ColumnRef { fields, location });
                    return Ok(Node::AIndirection(Box::new(AIndirection {
                        arg,
                        indirection: rest,
                    })));
                }
                IndirectionEl::AStar if i + 1 < ind.len() => {
                    return Err(self.yyerror("improper use of \"*\""));
                }
                _ => {}
            }
        }
        let mut fields = vec![ColumnField::String(name)];
        fields.extend(ind.into_iter().map(field));
        Ok(Node::ColumnRef(ColumnRef { fields, location }))
    }

    /// check_func_name: `name indirection` used as a function or type name.
    pub(crate) fn func_name(&self, name: String, ind: Vec<IndirectionEl>) -> Result<Vec<String>> {
        let mut v = vec![name];
        for e in ind {
            match e {
                IndirectionEl::String(s) => v.push(s),
                _ => return Err(self.yyerror("syntax error")),
            }
        }
        Ok(v)
    }

    /// A c_expr starting with a name: columnref, func_expr, or
    /// `func_name Sconst` / `func_name '(' args ')' Sconst` (typed literals).
    fn name_expr(&mut self) -> Result<Node> {
        let t = self.tok()?;
        let tok = self.next()?;
        let loc = tok.start as Loc;
        let name = name_text(tok);
        let ind = if is_col_id(t) {
            self.opt_indirection()?
        } else {
            Vec::new()
        };
        match self.tok()? {
            T::Ch('(') | T::SConst => {
                // func_name: type_function_name | ColId indirection
                if ind.is_empty() && !is_type_function_name(t) {
                    return self.syntax_error();
                }
                let funcname = self.func_name(name, ind)?;
                if self.tok()? == T::SConst {
                    let (s, sloc) = self.sconst()?;
                    let tn = TypeName {
                        names: funcname,
                        location: loc,
                        ..TypeName::default()
                    };
                    return Ok(string_const_cast(s, sloc, tn));
                }
                let (fc, plain, order_loc) = self.func_application(funcname, loc)?;
                if plain && self.tok()? == T::SConst {
                    // generic syntax with a type modifier
                    for a in &fc.args {
                        if let Node::NamedArgExpr(na) = a {
                            return Err(errors::error!(
                                errors::sqlstate::SYNTAX_ERROR,
                                "type modifier cannot have parameter name"
                            )
                            .position(self.pos(na.location)));
                        }
                    }
                    if !fc.agg_order.is_empty() {
                        return Err(errors::error!(
                            errors::sqlstate::SYNTAX_ERROR,
                            "type modifier cannot have ORDER BY"
                        )
                        .position(self.pos(order_loc)));
                    }
                    let (s, sloc) = self.sconst()?;
                    let tn = TypeName {
                        names: fc.funcname,
                        typmods: fc.args,
                        location: loc,
                        ..TypeName::default()
                    };
                    return Ok(string_const_cast(s, sloc, tn));
                }
                self.func_expr_suffix(fc)
            }
            _ if is_col_id(t) => self.column_ref(name, ind, loc),
            _ => self.syntax_error(),
        }
    }

    /// func_application, at the '('. Returns the call, whether it was the plain
    /// `func_name '(' func_arg_list opt_sort_clause ')'` form, and the ORDER BY location.
    pub(crate) fn func_application(
        &mut self,
        funcname: Vec<String>,
        location: Loc,
    ) -> Result<(FuncCall, bool, Loc)> {
        let mut fc = func_call(funcname, Vec::new(), CoercionForm::ExplicitCall, location);
        let mut plain = false;
        self.expect(T::Ch('('))?;
        match self.tok()? {
            T::Ch(')') => {}
            T::Ch('*') => {
                self.skip()?;
                fc.agg_star = true;
            }
            T::Kw(K::VARIADIC) => {
                self.skip()?;
                fc.args.push(self.func_arg_expr()?);
                fc.func_variadic = true;
            }
            t => {
                if matches!(t, T::Kw(K::ALL | K::DISTINCT)) {
                    self.skip()?;
                    fc.agg_distinct = t == T::Kw(K::DISTINCT);
                } else {
                    plain = true;
                }
                fc.args.push(self.func_arg_expr()?);
                while self.eat(T::Ch(','))? {
                    if plain && self.eat_kw(K::VARIADIC)? {
                        fc.args.push(self.func_arg_expr()?);
                        fc.func_variadic = true;
                        plain = false;
                        break;
                    }
                    fc.args.push(self.func_arg_expr()?);
                }
            }
        }
        let mut order_loc = -1;
        if !fc.agg_star && !fc.args.is_empty() && self.tok()? == T::Kw(K::ORDER) {
            order_loc = self.loc()?;
            fc.agg_order = self.sort_clause()?;
        }
        self.expect(T::Ch(')'))?;
        Ok((fc, plain, order_loc))
    }

    /// func_arg_expr: a_expr | param_name (:= | =>) a_expr
    pub(crate) fn func_arg_expr_pub(&mut self) -> Result<Node> {
        self.func_arg_expr()
    }

    fn func_arg_expr(&mut self) -> Result<Node> {
        if is_type_function_name(self.tok()?)
            && matches!(self.tok_n(1)?, T::ColonEquals | T::EqualsGreater)
        {
            let tok = self.next()?;
            let location = tok.start as Loc;
            let name = name_text(tok);
            self.skip()?;
            let arg = self.a_expr()?;
            return Ok(Node::NamedArgExpr(Box::new(NamedArgExpr {
                arg,
                name,
                argnumber: -1,
                location,
            })));
        }
        self.a_expr()
    }

    // ---- func_expr_common_subexpr ----

    /// Does keyword `k` (the current token) start a func_expr_common_subexpr?
    pub(crate) fn common_subexpr_start(&mut self, k: K) -> Result<bool> {
        Ok(match k {
            K::CURRENT_DATE
            | K::CURRENT_TIME
            | K::CURRENT_TIMESTAMP
            | K::LOCALTIME
            | K::LOCALTIMESTAMP
            | K::CURRENT_ROLE
            | K::CURRENT_USER
            | K::SESSION_USER
            | K::USER
            | K::CURRENT_CATALOG
            | K::SYSTEM_USER
            | K::CAST => true,
            K::CURRENT_SCHEMA => self.tok_n(1)? != T::Ch('('),
            K::COLLATION => self.tok_n(1)? == T::Kw(K::FOR),
            K::COALESCE
            | K::GREATEST
            | K::LEAST
            | K::NULLIF
            | K::EXTRACT
            | K::POSITION
            | K::SUBSTRING
            | K::TRIM
            | K::OVERLAY
            | K::TREAT
            | K::NORMALIZE
            | K::GROUPING
            | K::MERGE_ACTION => self.tok_n(1)? == T::Ch('('),
            k if super::xmljson::is_xml_json_func(k) => self.tok_n(1)? == T::Ch('('),
            _ => false,
        })
    }

    pub(crate) fn func_expr_common_subexpr(&mut self) -> Result<Node> {
        use SqlValueFunctionOp as S;
        let T::Kw(k) = self.tok()? else {
            return self.syntax_error();
        };
        let loc = self.skip()?;
        let svf = |op, typmod| {
            Node::SqlValueFunction(SqlValueFunction {
                op,
                typmod,
                location: loc,
            })
        };
        let sql = CoercionForm::SqlSyntax;
        match k {
            K::CURRENT_DATE => return Ok(svf(S::CurrentDate, -1)),
            K::CURRENT_ROLE => return Ok(svf(S::CurrentRole, -1)),
            K::CURRENT_USER => return Ok(svf(S::CurrentUser, -1)),
            K::SESSION_USER => return Ok(svf(S::SessionUser, -1)),
            K::USER => return Ok(svf(S::User, -1)),
            K::CURRENT_CATALOG => return Ok(svf(S::CurrentCatalog, -1)),
            K::CURRENT_SCHEMA => return Ok(svf(S::CurrentSchema, -1)),
            K::SYSTEM_USER => return Ok(sys_func("system_user", Vec::new(), sql, loc)),
            K::CURRENT_TIME | K::CURRENT_TIMESTAMP | K::LOCALTIME | K::LOCALTIMESTAMP => {
                let (plain, with_n) = match k {
                    K::CURRENT_TIME => (S::CurrentTime, S::CurrentTimeN),
                    K::CURRENT_TIMESTAMP => (S::CurrentTimestamp, S::CurrentTimestampN),
                    K::LOCALTIME => (S::Localtime, S::LocaltimeN),
                    _ => (S::Localtimestamp, S::LocaltimestampN),
                };
                if !self.eat(T::Ch('('))? {
                    return Ok(svf(plain, -1));
                }
                let (n, _) = self.iconst()?;
                self.expect(T::Ch(')'))?;
                return Ok(svf(with_n, n));
            }
            _ => {}
        }
        if super::xmljson::is_xml_json_func(k) {
            return self.xml_json_func(k, loc);
        }
        if k == K::COLLATION {
            self.expect_kw(K::FOR)?;
        }
        self.expect(T::Ch('('))?;
        let n = match k {
            K::CAST => {
                let arg = self.a_expr()?;
                self.expect_kw(K::AS)?;
                let tn = self.typename()?;
                type_cast(arg, tn, loc)
            }
            K::COLLATION => {
                let e = self.a_expr()?;
                sys_func("pg_collation_for", vec![e], sql, loc)
            }
            K::GROUPING => Node::GroupingFunc(GroupingFunc {
                args: self.expr_list()?,
                location: loc,
            }),
            K::MERGE_ACTION => Node::MergeSupportFunc(MergeSupportFunc { location: loc }),
            K::COALESCE => Node::CoalesceExpr(CoalesceExpr {
                args: self.expr_list()?,
                location: loc,
            }),
            K::GREATEST | K::LEAST => Node::MinMaxExpr(MinMaxExpr {
                op: if k == K::GREATEST {
                    MinMaxOp::IsGreatest
                } else {
                    MinMaxOp::IsLeast
                },
                args: self.expr_list()?,
                location: loc,
            }),
            K::NULLIF => {
                let a = self.a_expr()?;
                self.expect(T::Ch(','))?;
                let b = self.a_expr()?;
                op(AExprKind::Nullif, "=", Some(a), Some(b), loc)
            }
            K::EXTRACT => {
                // extract_arg: IDENT | YEAR_P ... SECOND_P | Sconst
                let t = self.tok()?;
                let arg = match t {
                    T::Ident
                    | T::SConst
                    | T::Kw(
                        K::YEAR_P | K::MONTH_P | K::DAY_P | K::HOUR_P | K::MINUTE_P | K::SECOND_P,
                    ) => {
                        let tok = self.next()?;
                        let aloc = tok.start as Loc;
                        let s = if t == T::SConst {
                            sconst_text(tok)
                        } else {
                            name_text(tok)
                        };
                        string_const(s, aloc)
                    }
                    _ => return self.syntax_error(),
                };
                self.expect_kw(K::FROM)?;
                let e = self.a_expr()?;
                sys_func("extract", vec![arg, e], sql, loc)
            }
            K::POSITION => {
                let needle = self.b_expr()?;
                self.expect_kw(K::IN_P)?;
                let hay = self.b_expr()?;
                sys_func("position", vec![hay, needle], sql, loc)
            }
            K::SUBSTRING | K::OVERLAY => return self.substring_overlay(k, loc),
            K::TREAT => {
                let arg = self.a_expr()?;
                self.expect_kw(K::AS)?;
                let tn = self.typename()?;
                let name = tn.names.last().cloned().unwrap_or_default();
                sys_func(&name, vec![arg], CoercionForm::ExplicitCall, loc)
            }
            K::TRIM => {
                let f = match self.tok()? {
                    T::Kw(K::BOTH) => Some("btrim"),
                    T::Kw(K::LEADING) => Some("ltrim"),
                    T::Kw(K::TRAILING) => Some("rtrim"),
                    _ => None,
                };
                if f.is_some() {
                    self.skip()?;
                }
                // trim_list: a_expr FROM expr_list | FROM expr_list | expr_list
                let args = if self.eat_kw(K::FROM)? {
                    self.expr_list()?
                } else {
                    let mut v = self.expr_list()?;
                    if v.len() == 1 && self.eat_kw(K::FROM)? {
                        let chars = v.pop().expect("one");
                        v = self.expr_list()?;
                        v.push(chars);
                    }
                    v
                };
                sys_func(f.unwrap_or("btrim"), args, sql, loc)
            }
            K::NORMALIZE => {
                let mut args = vec![self.a_expr()?];
                if self.eat(T::Ch(','))? {
                    let form = match self.tok()? {
                        T::Kw(f @ (K::NFC | K::NFD | K::NFKC | K::NFKD)) => f,
                        _ => return self.syntax_error(),
                    };
                    let floc = self.skip()?;
                    args.push(string_const(form.text().to_uppercase(), floc));
                }
                sys_func("normalize", args, sql, loc)
            }
            _ => return self.syntax_error(),
        };
        self.expect(T::Ch(')'))?;
        Ok(n)
    }

    /// SUBSTRING '(' substr_list | func_arg_list_opt ')' and
    /// OVERLAY '(' overlay_list | func_arg_list_opt ')', after the '('.
    fn substring_overlay(&mut self, k: K, loc: Loc) -> Result<Node> {
        let plain = |p: &mut Self, args| -> Result<Node> {
            p.expect(T::Ch(')'))?;
            let name = vec![k.text().to_owned()];
            let fc = func_call(name, args, CoercionForm::ExplicitCall, loc);
            Ok(Node::FuncCall(Box::new(fc)))
        };
        if self.tok()? == T::Ch(')') {
            return plain(self, Vec::new());
        }
        let first =
            if k == K::SUBSTRING && !matches!(self.tok_n(1)?, T::ColonEquals | T::EqualsGreater) {
                self.a_expr_top(Top::Substring)?
            } else {
                self.func_arg_expr()?
            };
        let sql = CoercionForm::SqlSyntax;
        let special = !matches!(first, Node::NamedArgExpr(_));
        let args = match (k, self.tok()?) {
            (K::OVERLAY, T::Kw(K::PLACING)) if special => {
                self.skip()?;
                let b = self.a_expr()?;
                self.expect_kw(K::FROM)?;
                let c = self.a_expr()?;
                let mut v = vec![first, b, c];
                if self.eat_kw(K::FOR)? {
                    v.push(self.a_expr()?);
                }
                v
            }
            (K::SUBSTRING, T::Kw(K::FROM)) if special => {
                self.skip()?;
                let from = self.a_expr()?;
                if self.eat_kw(K::FOR)? {
                    vec![first, from, self.a_expr()?]
                } else {
                    vec![first, from]
                }
            }
            (K::SUBSTRING, T::Kw(K::FOR)) if special => {
                self.skip()?;
                let count = self.a_expr()?;
                if self.eat_kw(K::FROM)? {
                    vec![first, self.a_expr()?, count]
                } else {
                    let cast = type_cast(count, system_type("int4", -1), -1);
                    vec![first, int_const(1, -1), cast]
                }
            }
            (K::SUBSTRING, T::Kw(K::SIMILAR)) if special => {
                self.skip()?;
                let pat = self.a_expr()?;
                self.expect_kw(K::ESCAPE)?;
                vec![first, pat, self.a_expr()?]
            }
            _ => {
                let mut args = vec![first];
                while self.eat(T::Ch(','))? {
                    args.push(self.func_arg_expr()?);
                }
                return plain(self, args);
            }
        };
        self.expect(T::Ch(')'))?;
        Ok(sys_func(k.text(), args, sql, loc))
    }

    // ---- typed literals and Typename ----

    /// Does keyword `k` start `ConstTypename Sconst` / `ConstInterval ...`
    /// here (rather than being a column name)?
    fn const_typename_start(&mut self, k: K) -> Result<bool> {
        let n = self.tok_n(1)?;
        Ok(match k {
            K::INT_P | K::INTEGER | K::SMALLINT | K::BIGINT | K::REAL | K::BOOLEAN_P | K::JSON => {
                n == T::SConst
            }
            K::FLOAT_P | K::DECIMAL_P | K::DEC | K::NUMERIC | K::VARCHAR | K::INTERVAL => {
                matches!(n, T::SConst | T::Ch('('))
            }
            K::DOUBLE_P => n == T::Kw(K::PRECISION),
            K::BIT | K::CHARACTER | K::CHAR_P | K::NCHAR => {
                matches!(n, T::SConst | T::Ch('(') | T::Kw(K::VARYING))
            }
            K::NATIONAL => matches!(n, T::Kw(K::CHARACTER | K::CHAR_P)),
            K::TIMESTAMP | K::TIME => {
                matches!(n, T::SConst | T::Ch('(') | T::WithLa | T::WithoutLa)
            }
            _ => false,
        })
    }

    /// `ConstTypename Sconst`, `ConstInterval Sconst opt_interval`,
    /// `ConstInterval '(' Iconst ')' Sconst`.
    fn const_typename_literal(&mut self) -> Result<Node> {
        if self.tok()? == T::Kw(K::INTERVAL) {
            let loc = self.skip()?;
            let mut tn = system_type("interval", loc);
            if self.eat(T::Ch('('))? {
                let (n, nloc) = self.iconst()?;
                self.expect(T::Ch(')'))?;
                tn.typmods = vec![int_const(INTERVAL_FULL_RANGE, -1), int_const(n, nloc)];
                let (s, sloc) = self.sconst()?;
                return Ok(string_const_cast(s, sloc, tn));
            }
            let (s, sloc) = self.sconst()?;
            tn.typmods = self.opt_interval()?;
            return Ok(string_const_cast(s, sloc, tn));
        }
        let tn = self.simple_typename(true)?;
        let (s, sloc) = self.sconst()?;
        Ok(string_const_cast(s, sloc, tn))
    }

    /// Typename: [SETOF] SimpleTypename opt_array_bounds | ... ARRAY ['[' Iconst ']']
    pub(crate) fn typename(&mut self) -> Result<TypeName> {
        let setof = self.eat_kw(K::SETOF)?;
        let mut tn = self.simple_typename(false)?;
        tn.setof = setof;
        if self.eat_kw(K::ARRAY)? {
            if self.eat(T::Ch('['))? {
                let (n, _) = self.iconst()?;
                self.expect(T::Ch(']'))?;
                tn.array_bounds = vec![n];
            } else {
                tn.array_bounds = vec![-1];
            }
            return Ok(tn);
        }
        while self.eat(T::Ch('['))? {
            if self.eat(T::Ch(']'))? {
                tn.array_bounds.push(-1);
            } else {
                let (n, _) = self.iconst()?;
                self.expect(T::Ch(']'))?;
                tn.array_bounds.push(n);
            }
        }
        Ok(tn)
    }

    /// '(' Iconst ')' as a one-element typmod list.
    fn paren_iconst_typmod(&mut self) -> Result<Vec<Node>> {
        if !self.eat(T::Ch('('))? {
            return Ok(Vec::new());
        }
        let (n, nloc) = self.iconst()?;
        self.expect(T::Ch(')'))?;
        Ok(vec![int_const(n, nloc)])
    }

    /// opt_type_modifiers: '(' expr_list ')'
    fn opt_type_modifiers(&mut self) -> Result<Vec<Node>> {
        if !self.eat(T::Ch('('))? {
            return Ok(Vec::new());
        }
        let v = self.expr_list()?;
        self.expect(T::Ch(')'))?;
        Ok(v)
    }

    /// SimpleTypename; `konst` selects ConstTypename's defaults (CHAR and BIT
    /// without a length get no typmod instead of length 1).
    fn simple_typename(&mut self, konst: bool) -> Result<TypeName> {
        let t = self.tok()?;
        let loc = self.loc()?;
        let simple = |p: &mut Self, name| -> Result<TypeName> {
            p.skip()?;
            Ok(system_type(name, loc))
        };
        match t {
            T::Kw(K::INT_P | K::INTEGER) => simple(self, "int4"),
            T::Kw(K::SMALLINT) => simple(self, "int2"),
            T::Kw(K::BIGINT) => simple(self, "int8"),
            T::Kw(K::REAL) => simple(self, "float4"),
            T::Kw(K::BOOLEAN_P) => simple(self, "bool"),
            T::Kw(K::JSON) => simple(self, "json"),
            T::Kw(K::DOUBLE_P) if self.tok_n(1)? == T::Kw(K::PRECISION) => {
                self.skip()?;
                simple(self, "float8")
            }
            T::Kw(K::FLOAT_P) => {
                self.skip()?;
                if !self.eat(T::Ch('('))? {
                    return Ok(system_type("float8", loc));
                }
                let (p, ploc) = self.iconst()?;
                self.expect(T::Ch(')'))?;
                let code = errors::sqlstate::INVALID_PARAMETER_VALUE;
                if p < 1 {
                    Err(
                        errors::error!(code, "precision for type float must be at least 1 bit")
                            .position(self.pos(ploc)),
                    )
                } else if p <= 24 {
                    Ok(system_type("float4", loc))
                } else if p <= 53 {
                    Ok(system_type("float8", loc))
                } else {
                    Err(
                        errors::error!(code, "precision for type float must be less than 54 bits")
                            .position(self.pos(ploc)),
                    )
                }
            }
            T::Kw(K::DECIMAL_P | K::DEC | K::NUMERIC) => {
                self.skip()?;
                let mut tn = system_type("numeric", loc);
                tn.typmods = self.opt_type_modifiers()?;
                Ok(tn)
            }
            T::Kw(K::BIT) => {
                self.skip()?;
                let varying = self.eat_kw(K::VARYING)?;
                let mut tn = system_type(if varying { "varbit" } else { "bit" }, loc);
                if self.tok()? == T::Ch('(') {
                    tn.typmods = self.opt_type_modifiers()?;
                } else if !varying && !konst {
                    tn.typmods = vec![int_const(1, -1)];
                }
                Ok(tn)
            }
            T::Kw(K::CHARACTER | K::CHAR_P | K::VARCHAR | K::NATIONAL | K::NCHAR) => {
                self.skip()?;
                let name = match t {
                    T::Kw(K::VARCHAR) => "varchar",
                    _ => {
                        if t == T::Kw(K::NATIONAL) && !self.eat_kw(K::CHARACTER)? {
                            self.expect_kw(K::CHAR_P)?;
                        }
                        if self.eat_kw(K::VARYING)? {
                            "varchar"
                        } else {
                            "bpchar"
                        }
                    }
                };
                let mut tn = system_type(name, loc);
                tn.typmods = self.paren_iconst_typmod()?;
                if tn.typmods.is_empty() && name == "bpchar" && !konst {
                    tn.typmods = vec![int_const(1, -1)];
                }
                Ok(tn)
            }
            T::Kw(K::TIMESTAMP | K::TIME) => {
                self.skip()?;
                let typmods = self.paren_iconst_typmod()?;
                let tz = match self.tok()? {
                    T::WithLa | T::WithoutLa => {
                        let with = self.next()?.kind == TokenKind::WithLa;
                        self.expect_kw(K::TIME)?;
                        self.expect_kw(K::ZONE)?;
                        with
                    }
                    _ => false,
                };
                let name = match (t == T::Kw(K::TIME), tz) {
                    (false, false) => "timestamp",
                    (false, true) => "timestamptz",
                    (true, false) => "time",
                    (true, true) => "timetz",
                };
                let mut tn = system_type(name, loc);
                tn.typmods = typmods;
                Ok(tn)
            }
            T::Kw(K::INTERVAL) => {
                self.skip()?;
                let mut tn = system_type("interval", loc);
                if self.eat(T::Ch('('))? {
                    let (n, nloc) = self.iconst()?;
                    self.expect(T::Ch(')'))?;
                    tn.typmods = vec![int_const(INTERVAL_FULL_RANGE, -1), int_const(n, nloc)];
                } else {
                    tn.typmods = self.opt_interval()?;
                }
                Ok(tn)
            }
            _ if is_type_function_name(t) => {
                // GenericType: type_function_name [attrs] opt_type_modifiers
                let mut names = vec![name_text(self.next()?)];
                while self.eat(T::Ch('.'))? {
                    names.push(self.col_label()?);
                }
                let typmods = self.opt_type_modifiers()?;
                Ok(TypeName {
                    names,
                    typmods,
                    location: loc,
                    ..TypeName::default()
                })
            }
            _ => self.syntax_error(),
        }
    }

    /// opt_interval
    pub(crate) fn opt_interval(&mut self) -> Result<Vec<Node>> {
        let loc = self.loc()?;
        let to = |p: &mut Self| p.eat_kw(K::TO);
        Ok(match self.tok()? {
            T::Kw(K::YEAR_P) => {
                self.skip()?;
                if to(self)? {
                    self.expect_kw(K::MONTH_P)?;
                    vec![interval_mask(YEAR | MONTH, loc)]
                } else {
                    vec![interval_mask(YEAR, loc)]
                }
            }
            T::Kw(K::MONTH_P) => {
                self.skip()?;
                vec![interval_mask(MONTH, loc)]
            }
            T::Kw(K::DAY_P) => {
                self.skip()?;
                if !to(self)? {
                    vec![interval_mask(DAY, loc)]
                } else if self.eat_kw(K::HOUR_P)? {
                    vec![interval_mask(DAY | HOUR, loc)]
                } else if self.eat_kw(K::MINUTE_P)? {
                    vec![interval_mask(DAY | HOUR | MINUTE, loc)]
                } else {
                    self.interval_second(DAY | HOUR | MINUTE | SECOND, loc)?
                }
            }
            T::Kw(K::HOUR_P) => {
                self.skip()?;
                if !to(self)? {
                    vec![interval_mask(HOUR, loc)]
                } else if self.eat_kw(K::MINUTE_P)? {
                    vec![interval_mask(HOUR | MINUTE, loc)]
                } else {
                    self.interval_second(HOUR | MINUTE | SECOND, loc)?
                }
            }
            T::Kw(K::MINUTE_P) => {
                self.skip()?;
                if to(self)? {
                    self.interval_second(MINUTE | SECOND, loc)?
                } else {
                    vec![interval_mask(MINUTE, loc)]
                }
            }
            T::Kw(K::SECOND_P) => self.interval_second(SECOND, loc)?,
            _ => Vec::new(),
        })
    }

    /// interval_second, with its mask replaced by `mask` at `loc` (for `X TO SECOND`).
    fn interval_second(&mut self, mask: i32, loc: Loc) -> Result<Vec<Node>> {
        self.expect_kw(K::SECOND_P)?;
        let mut v = vec![interval_mask(mask, loc)];
        if self.eat(T::Ch('('))? {
            let (n, nloc) = self.iconst()?;
            self.expect(T::Ch(')'))?;
            v.push(int_const(n, nloc));
        }
        Ok(v)
    }
}

impl Parser<'_, '_> {
    /// func_expr after func_application: within_group_clause filter_clause
    /// null_treatment over_clause.
    pub(crate) fn func_expr_suffix(&mut self, mut fc: FuncCall) -> Result<Node> {
        if self.kw(K::WITHIN)? {
            let wloc = self.skip()?;
            self.expect_kw(K::GROUP_P)?;
            self.expect(T::Ch('('))?;
            let order = self.sort_clause()?;
            self.expect(T::Ch(')'))?;
            let msg = if !fc.agg_order.is_empty() {
                Some("cannot use multiple ORDER BY clauses with WITHIN GROUP")
            } else if fc.agg_distinct {
                Some("cannot use DISTINCT with WITHIN GROUP")
            } else if fc.func_variadic {
                Some("cannot use VARIADIC with WITHIN GROUP")
            } else {
                None
            };
            if let Some(m) = msg {
                // Raised when func_expr is reduced, after the whole call.
                self.filter_clause()?;
                self.null_treatment()?;
                self.over_clause()?;
                return Err(
                    errmsg(errors::sqlstate::SYNTAX_ERROR, m, Vec::new()).position(self.pos(wloc))
                );
            }
            fc.agg_order = order;
            fc.agg_within_group = true;
        }
        fc.agg_filter = self.filter_clause()?;
        fc.ignore_nulls = self.null_treatment()?;
        fc.over = self.over_clause()?;
        Ok(Node::FuncCall(Box::new(fc)))
    }

    /// null_treatment: IGNORE NULLS | RESPECT NULLS
    fn null_treatment(&mut self) -> Result<i32> {
        if matches!(self.tok()?, T::Kw(K::IGNORE_P | K::RESPECT_P)) {
            let ignore = self.next()?.kind == TokenKind::Keyword(K::IGNORE_P);
            self.expect_kw(K::NULLS_P)?;
            return Ok(if ignore {
                PARSER_IGNORE_NULLS
            } else {
                PARSER_RESPECT_NULLS
            });
        }
        Ok(NO_NULLTREATMENT)
    }

    /// filter_clause: FILTER '(' WHERE a_expr ')'
    pub(crate) fn filter_clause(&mut self) -> Result<Option<Node>> {
        if !self.eat_kw(K::FILTER)? {
            return Ok(None);
        }
        self.expect(T::Ch('('))?;
        self.expect_kw(K::WHERE)?;
        let e = self.a_expr()?;
        self.expect(T::Ch(')'))?;
        Ok(Some(e))
    }

    /// over_clause: OVER window_specification | OVER ColId
    pub(crate) fn over_clause(&mut self) -> Result<Option<Box<WindowDef>>> {
        if !self.eat_kw(K::OVER)? {
            return Ok(None);
        }
        if self.tok()? == T::Ch('(') {
            return Ok(Some(Box::new(self.window_specification()?)));
        }
        let (name, location) = self.col_id_loc()?;
        Ok(Some(Box::new(WindowDef {
            name: Some(name),
            frame_options: FRAMEOPTION_DEFAULTS,
            location,
            ..WindowDef::default()
        })))
    }

    /// Does func_expr_windowless start here?
    pub(crate) fn func_expr_windowless_start(&mut self) -> Result<bool> {
        let t = self.tok()?;
        let n = self.tok_n(1)?;
        if let T::Kw(k) = t {
            if self.common_subexpr_start(k)? {
                return Ok(true);
            }
            if matches!(k, K::JSON_OBJECTAGG | K::JSON_ARRAYAGG) && n == T::Ch('(') {
                return Ok(true);
            }
        }
        Ok(
            (is_type_function_name(t) && (n == T::Ch('(') || !is_col_id(t)))
                || (is_col_id(t) && n == T::Ch('.')),
        )
    }

    /// func_expr_windowless: func_application | func_expr_common_subexpr | json_aggregate_func
    pub(crate) fn func_expr_windowless(&mut self) -> Result<Node> {
        if let T::Kw(k) = self.tok()? {
            if self.common_subexpr_start(k)? {
                return self.func_expr_common_subexpr();
            }
            if matches!(k, K::JSON_OBJECTAGG | K::JSON_ARRAYAGG) && self.tok_n(1)? == T::Ch('(') {
                return self.json_aggregate_func();
            }
        }
        let loc = self.loc()?;
        let name = self.func_name_list()?;
        let (fc, _, _) = self.func_application(name, loc)?;
        Ok(Node::FuncCall(Box::new(fc)))
    }

    /// SimpleTypename (not ConstTypename).
    pub(crate) fn simple_typename_pub(&mut self) -> Result<TypeName> {
        self.simple_typename(false)
    }

    /// AexprConst
    pub(crate) fn aexpr_const(&mut self) -> Result<Node> {
        match self.tok()? {
            T::IConst(_) | T::FConst | T::SConst | T::BConst | T::XConst => self.c_expr(),
            T::Kw(K::TRUE_P | K::FALSE_P | K::NULL_P) => self.c_expr(),
            T::Kw(k) if self.const_typename_start(k)? => self.const_typename_literal(),
            t if is_type_function_name(t) || is_col_id(t) => {
                // func_name Sconst | func_name '(' func_arg_list ')' Sconst
                let n = self.name_expr()?;
                match n {
                    Node::TypeCast(_) => Ok(n),
                    _ => self.syntax_error(),
                }
            }
            _ => self.syntax_error(),
        }
    }
}

impl Parser<'_, '_> {
    /// `row OVERLAPS row`, if `e` is a row constructor starting at `start`
    /// and OVERLAPS follows.
    fn opt_overlaps(&mut self, e: Node, start: Loc) -> Result<Node> {
        let Node::RowExpr(l) = &e else {
            return Ok(e);
        };
        if l.location != start || self.tok()? != T::Kw(K::OVERLAPS) {
            return Ok(e);
        }
        let oloc = self.skip()?;
        let rstart = self.loc()?;
        // row: ROW '(' [expr_list] ')' | '(' expr_list ',' a_expr ')'
        let mut r_args = Vec::new();
        if self.eat_kw(K::ROW)? {
            self.expect(T::Ch('('))?;
            if self.tok()? != T::Ch(')') {
                r_args = self.expr_list()?;
            }
        } else {
            self.expect(T::Ch('('))?;
            r_args.push(self.a_expr()?);
            if self.tok()? != T::Ch(',') {
                return self.syntax_error();
            }
            while self.eat(T::Ch(','))? {
                r_args.push(self.a_expr()?);
            }
        }
        self.expect(T::Ch(')'))?;
        let Node::RowExpr(l) = e else { unreachable!() };
        let err = |p: &Self, m: &'static str, loc| {
            Err(errmsg(errors::sqlstate::SYNTAX_ERROR, m, Vec::new()).position(p.pos(loc)))
        };
        if l.args.len() != 2 {
            return err(
                self,
                "wrong number of parameters on left side of OVERLAPS expression",
                start,
            );
        }
        if r_args.len() != 2 {
            return err(
                self,
                "wrong number of parameters on right side of OVERLAPS expression",
                rstart,
            );
        }
        let mut args = l.args;
        args.extend(r_args);
        Ok(sys_func("overlaps", args, CoercionForm::SqlSyntax, oloc))
    }
}
