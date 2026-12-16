//! Grammar tests.
//!
//! - `corpus.sql`: statements from upstream's regression `.sql` files that
//!   stock 19.0 accepts; all must parse.
//! - `stock_cases.txt`: hand-written statements (precedence, keyword
//!   ambiguities, error positions) with the result a stock 19.0 server gave:
//!   OK, or the exact syntax error message and cursor position.
//! - Structural checks below for precedence and gram.y's desugaring, which
//!   later phases print (ruleutils, EXPLAIN), so they must match upstream.

use errors::{PgError, Severity};
use parser::ast::*;
use parser::{LexerOptions, raw_parser};

fn parse(sql: &str) -> Result<Vec<RawStmt>, PgError> {
    raw_parser(sql, LexerOptions::default(), &mut Vec::new())
}

fn err(sql: &str) -> (String, u32) {
    match parse(sql) {
        Ok(t) => panic!("{sql:?}: expected an error, got {t:?}"),
        Err(e) => (e.message.render(), e.position.unwrap_or(0)),
    }
}

fn one(sql: &str) -> Stmt {
    let mut v = parse(sql).unwrap_or_else(|e| panic!("{sql:?}: {}", e.message.render()));
    assert_eq!(v.len(), 1, "{sql:?}");
    v.pop().unwrap().stmt
}

fn select(sql: &str) -> SelectStmt {
    match one(sql) {
        Stmt::Select(s) => *s,
        s => panic!("not a select: {s:?}"),
    }
}

/// The first target expression of `SELECT <expr>`.
fn expr(e: &str) -> Node {
    let mut s = select(&format!("select {e}"));
    s.target_list.remove(0).val.unwrap()
}

/// A compact rendering of an expression tree for precedence assertions.
fn show(n: &Node) -> String {
    let list = |v: &[Node]| v.iter().map(show).collect::<Vec<_>>().join(", ");
    match n {
        Node::AConst(c) => match &c.val {
            None => "NULL".into(),
            Some(Value::Integer(i)) => i.to_string(),
            Some(Value::Float(f)) => f.clone(),
            Some(Value::Boolean(b)) => b.to_string(),
            Some(Value::String(s)) => format!("'{s}'"),
            Some(Value::BitString(s)) => format!("B{s}"),
        },
        Node::ColumnRef(c) => c
            .fields
            .iter()
            .map(|f| match f {
                ColumnField::String(s) => s.clone(),
                ColumnField::AStar => "*".into(),
            })
            .collect::<Vec<_>>()
            .join("."),
        Node::ParamRef(p) => format!("${}", p.number),
        Node::AExpr(a) => {
            let op = a.name.join(".");
            let op = match a.kind {
                AExprKind::Op => op,
                k => format!("{k:?}:{op}"),
            };
            match (&a.lexpr, &a.rexpr) {
                (Some(l), Some(r)) => format!("({} {op} {})", show(l), show(r)),
                (None, Some(r)) => format!("({op} {})", show(r)),
                _ => format!("({op})"),
            }
        }
        Node::List(v) => format!("[{}]", list(v)),
        Node::BoolExpr(b) => {
            let args: Vec<_> = b.args.iter().map(show).collect();
            format!(
                "({} {})",
                format!("{:?}", b.boolop).to_uppercase(),
                args.join(" ")
            )
        }
        Node::TypeCast(t) => format!("({}::{})", show(&t.arg), t.type_name.names.join(".")),
        Node::CollateClause(c) => format!(
            "({} COLLATE {})",
            show(c.arg.as_ref().unwrap()),
            c.collname.join(".")
        ),
        Node::FuncCall(f) => format!("{}({})", f.funcname.join("."), list(&f.args)),
        Node::NullTest(t) => format!("({} {:?})", show(&t.arg), t.nulltesttype),
        Node::BooleanTest(t) => format!("({} {:?})", show(&t.arg), t.booltesttype),
        Node::SubLink(s) => match &s.testexpr {
            Some(t) => format!("({} {:?}{:?} sub)", show(t), s.sub_link_type, s.oper_name),
            None => format!("{:?}(sub)", s.sub_link_type),
        },
        Node::RowExpr(r) => format!("ROW({})", list(&r.args)),
        Node::AIndirection(i) => format!("{}{:?}", show(&i.arg), i.indirection),
        n => format!("{n:?}"),
    }
}

fn shown(e: &str) -> String {
    show(&expr(e))
}

#[test]
fn corpus_parses() {
    let text = include_str!("corpus.sql");
    let mut n = 0;
    for block in text.split("-- next ").skip(1) {
        let (src, sql) = block.split_once('\n').unwrap();
        if let Err(e) = parse(sql) {
            panic!("{src}: {sql}\n=> {}", e.message.render());
        }
        n += 1;
    }
    assert!(n > 2000, "{n}");
}

#[test]
fn stock_cases() {
    let mut bad = Vec::new();
    for line in include_str!("stock_cases.txt").lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let mut f = line.split('\t');
        let (sql, want) = (f.next().unwrap(), f.next().unwrap());
        let got = match parse(sql) {
            Ok(_) => "OK".to_owned(),
            Err(e) => format!("{}\t{}", e.message.render(), e.position.unwrap_or(0)),
        };
        let want = match f.next() {
            Some(pos) => format!("{want}\t{pos}"),
            None => want.to_owned(),
        };
        if got != want {
            bad.push(format!("{sql}\n   got:  {got}\n   want: {want}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn precedence() {
    assert_eq!(shown("1 + 2 * 3"), "(1 + (2 * 3))");
    assert_eq!(shown("1 - 2 - 3"), "((1 - 2) - 3)");
    assert_eq!(shown("2 ^ 3 ^ 2"), "((2 ^ 3) ^ 2)");
    assert_eq!(shown("-2 ^ 2"), "(-2 ^ 2)");
    assert_eq!(shown("- x ^ 2"), "((- x) ^ 2)");
    assert_eq!(shown("- x::int"), "(- (x::pg_catalog.int4))");
    assert_eq!(shown("a || b * c"), "(a || (b * c))");
    assert_eq!(shown("a + b || c"), "((a + b) || c)");
    assert_eq!(shown("@ a + b"), "(@ (a + b))");
    assert_eq!(shown("a or b and c"), "(OR a (AND b c))");
    assert_eq!(shown("a and b and c or d"), "(OR (AND a b c) d)");
    assert_eq!(shown("not a = b"), "(NOT (a = b))");
    assert_eq!(shown("a + not b = c"), "(a + (NOT (b = c)))");
    assert_eq!(shown("a = b is null"), "((a = b) IsNull)");
    assert_eq!(shown("a is null is null"), "((a IsNull) IsNull)");
    assert_eq!(shown("a is null + 1"), "((a IsNull) + 1)");
    assert_eq!(shown("a = b in (1)"), "(a = (b In:= [1]))");
    assert_eq!(shown("a in (1) in (true)"), "((a In:= [1]) In:= [true])");
    assert_eq!(shown("a is distinct from b = c"), "(a Distinct:= (b = c))");
    assert_eq!(
        shown("a between b + 1 and c or d"),
        "(OR (a Between:BETWEEN [(b + 1), c]) d)"
    );
    assert_eq!(shown("a || b collate \"C\""), "(a || (b COLLATE C))");
    assert_eq!(
        shown("a at time zone 'utc' + 1"),
        "(pg_catalog.timezone('utc', a) + 1)"
    );
    assert_eq!(shown("1 = any (x)"), "(1 OpAny:= x)");
    assert_eq!(shown("1 < all (select 1)"), "(1 All[\"<\"] sub)");
    assert_eq!(shown("1 in (select 1)"), "(1 Any[] sub)");
    assert_eq!(shown("1 not in (select 1)"), "(NOT (1 Any[] sub))");
    assert_eq!(shown("((select 1)) + 1"), "(Expr(sub) + 1)");
    assert_eq!(shown("((select 1), 2)"), "ROW(Expr(sub), 2)");
    assert_eq!(shown("(1, 2)"), "ROW(1, 2)");
    assert_eq!(shown("(1)"), "1");
}

#[test]
fn desugaring() {
    // gram.y's expansions that ruleutils/EXPLAIN print later
    assert_eq!(shown("x not like y"), "(x Like:!~~ y)");
    assert_eq!(
        shown("x like y escape z"),
        "(x Like:~~ pg_catalog.like_escape(y, z))"
    );
    assert_eq!(shown("x not ilike y"), "(x Ilike:!~~* y)");
    assert_eq!(
        shown("x similar to y"),
        "(x Similar:~ pg_catalog.similar_to_escape(y))"
    );
    assert_eq!(
        shown("x not between symmetric 1 and 2"),
        "(x NotBetweenSym:NOT BETWEEN SYMMETRIC [1, 2])"
    );
    assert_eq!(shown("x not in (1, 2)"), "(x In:<> [1, 2])");
    assert_eq!(shown("x is not distinct from y"), "(x NotDistinct:= y)");
    assert_eq!(shown("nullif(a, b)"), "(a Nullif:= b)");
    assert_eq!(shown("position(a in b)"), "pg_catalog.position(b, a)");
    assert_eq!(
        shown("substring(a for 2)"),
        "pg_catalog.substring(a, 1, (2::pg_catalog.int4))"
    );
    assert_eq!(
        shown("trim(leading 'x' from y)"),
        "pg_catalog.ltrim(y, 'x')"
    );
    assert_eq!(
        shown("extract(year from x)"),
        "pg_catalog.extract('year', x)"
    );
    assert_eq!(shown("x at local"), "pg_catalog.timezone(x)");
    assert_eq!(shown("x::text::int"), "((x::text)::pg_catalog.int4)");
    // doNegate folds into numeric constants and moves their location to the '-'
    let Node::AConst(c) = expr("- 5") else {
        panic!()
    };
    assert_eq!((c.val, c.location), (Some(Value::Integer(-5)), 7));
    let Node::AConst(c) = expr("-1.5") else {
        panic!()
    };
    assert_eq!(c.val, Some(Value::Float("-1.5".into())));
    assert_eq!(
        expr("-2147483648"),
        expr("- 2147483648"),
        "overflowing ints stay Float text"
    );
    let Node::AExpr(a) = expr("- 'x'") else {
        panic!()
    };
    let Some(Node::AConst(c)) = &a.rexpr else {
        panic!()
    };
    assert_eq!((c.location, a.location), (7, 7));
    // IN lists record their parentheses
    let Node::AExpr(a) = expr("x in (1, 2)") else {
        panic!()
    };
    assert_eq!(
        (a.location, a.rexpr_list_start, a.rexpr_list_end),
        (9, 12, 17)
    );
    // AND/OR flatten, keeping the first operator's location
    let Node::BoolExpr(b) = expr("a and b and c") else {
        panic!()
    };
    assert_eq!((b.args.len(), b.location), (3, 9));
}

fn cast_type(e: &str) -> TypeName {
    match expr(e) {
        Node::TypeCast(t) => t.type_name,
        n => panic!("{n:?}"),
    }
}

fn typmods(t: &TypeName) -> Vec<String> {
    t.typmods.iter().map(show).collect()
}

#[test]
fn system_type_names() {
    let t = |e: &str| {
        let t = cast_type(e);
        (t.names.join("."), typmods(&t))
    };
    let sys = |n: &str, m: &[&str]| {
        (
            format!("pg_catalog.{n}"),
            m.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        )
    };
    assert_eq!(t("x::int"), sys("int4", &[]));
    assert_eq!(t("x::integer"), sys("int4", &[]));
    assert_eq!(t("x::smallint"), sys("int2", &[]));
    assert_eq!(t("x::bigint"), sys("int8", &[]));
    assert_eq!(t("x::real"), sys("float4", &[]));
    assert_eq!(t("x::float"), sys("float8", &[]));
    assert_eq!(t("x::float(24)"), sys("float4", &[]));
    assert_eq!(t("x::float(25)"), sys("float8", &[]));
    assert_eq!(t("x::double precision"), sys("float8", &[]));
    assert_eq!(t("x::decimal(10, 2)"), sys("numeric", &["10", "2"]));
    assert_eq!(t("x::boolean"), sys("bool", &[]));
    assert_eq!(t("x::varchar(10)"), sys("varchar", &["10"]));
    assert_eq!(t("x::character varying"), sys("varchar", &[]));
    assert_eq!(t("x::char"), sys("bpchar", &["1"]));
    assert_eq!(t("x::national character(3)"), sys("bpchar", &["3"]));
    assert_eq!(t("x::bit"), sys("bit", &["1"]));
    assert_eq!(t("x::bit varying"), sys("varbit", &[]));
    assert_eq!(t("x::timestamp with time zone"), sys("timestamptz", &[]));
    assert_eq!(t("x::timestamp(3)"), sys("timestamp", &["3"]));
    assert_eq!(t("x::time without time zone"), sys("time", &[]));
    assert_eq!(t("x::time(2) with time zone"), sys("timetz", &["2"]));
    assert_eq!(
        t("x::interval day to second(3)"),
        sys("interval", &["7176", "3"])
    );
    assert_eq!(t("x::interval(2)"), sys("interval", &["32767", "2"]));
    assert_eq!(t("x::json"), sys("json", &[]));
    // typed literals: CHAR and BIT get no default length in ConstTypename
    assert_eq!(t("char 'x'"), sys("bpchar", &[]));
    assert_eq!(t("bit '1'"), sys("bit", &[]));
    assert_eq!(t("n'x'"), sys("bpchar", &[]));
    assert_eq!(t("interval '1' year to month"), sys("interval", &["6"]));
    let generic = cast_type("x::public.foo(1)[]");
    assert_eq!(generic.names, ["public", "foo"]);
    assert_eq!(
        (typmods(&generic), generic.array_bounds),
        (vec!["1".into()], vec![-1])
    );
    assert_eq!(cast_type("x::int array[3]").array_bounds, [3]);
    // locations: the cast's at '::', the type's at its first word; a typed
    // literal's cast has none, its string keeps its own
    let Node::TypeCast(c) = expr("x::int") else {
        panic!()
    };
    assert_eq!((c.location, c.type_name.location), (8, 10));
    let Node::TypeCast(c) = expr("date 'x'") else {
        panic!()
    };
    assert_eq!(
        (c.location, c.type_name.location, c.arg.location()),
        (-1, 7, 12)
    );
    assert_eq!(c.type_name.names, ["date"]);
}

#[test]
fn column_refs_and_labels() {
    let Node::AIndirection(i) = expr("a.b[1].c") else {
        panic!()
    };
    assert_eq!(show(&i.arg), "a.b");
    assert_eq!(i.indirection.len(), 2);
    assert_eq!(shown("t.*"), "t.*");
    // `a_expr BareColLabel`: a keyword operator not followed by an operand is a label
    let s = select("select 1 and from t");
    assert_eq!(s.target_list[0].name.as_deref(), Some("and"));
    let s = select("select x between, y is, z in from t");
    let names: Vec<_> = s
        .target_list
        .iter()
        .map(|t| t.name.clone().unwrap())
        .collect();
    assert_eq!(names, ["between", "is", "in"]);
    assert_eq!(
        err("select 1 or 2 and from t"),
        ("syntax error at or near \"from\"".into(), 19)
    );
    let s = select("select a as select, b c");
    assert_eq!(s.target_list[0].name.as_deref(), Some("select"));
    assert_eq!(s.target_list[1].name.as_deref(), Some("c"));
    assert_eq!(s.target_list[1].location, 20);
}

#[test]
fn select_structure() {
    let s = select("select 1 union select 2 intersect select 3 order by 1 limit 2 offset 1");
    assert_eq!(s.op, SetOperation::Union);
    assert_eq!(s.rarg.as_ref().unwrap().op, SetOperation::Intersect);
    assert_eq!(s.sort_clause.len(), 1);
    assert!(s.limit_count.is_some() && s.limit_offset.is_some());
    let s = select("select distinct a from t");
    assert_eq!(s.distinct_clause, Some(vec![]));
    let s = select("select 1 limit all");
    assert_eq!(
        s.limit_count,
        Some(Node::AConst(AConst {
            val: None,
            location: 15
        }))
    );
    let s = select("select 1 order by 1 fetch first row with ties");
    assert_eq!(s.limit_option, LimitOption::WithTies);
    assert_eq!(show(s.limit_count.as_ref().unwrap()), "1");
    let s = select("table only t");
    let TableRef::RangeVar(r) = &s.from_clause[0] else {
        panic!()
    };
    assert!(!r.inh);
    let s = select("select * from a.b.c x(p, q) left join (d natural join e) using (k) as j");
    let TableRef::JoinExpr(j) = &s.from_clause[0] else {
        panic!()
    };
    assert_eq!(j.jointype, JoinType::Left);
    assert_eq!(j.using_clause, ["k"]);
    let TableRef::RangeVar(a) = &j.larg else {
        panic!()
    };
    assert_eq!(
        (
            a.catalogname.as_deref(),
            a.schemaname.as_deref(),
            a.relname.as_str()
        ),
        (Some("a"), Some("b"), "c")
    );
    assert_eq!(a.alias.as_ref().unwrap().colnames, ["p", "q"]);
    let TableRef::JoinExpr(inner) = &j.rarg else {
        panic!()
    };
    assert!(inner.is_natural);
    let s = select("values (1, 2), (3, default)");
    assert_eq!(s.values_lists.len(), 2);
    assert!(matches!(s.values_lists[1][1], Node::SetToDefault(_)));
}

#[test]
fn statements() {
    let Stmt::Insert(i) = one("insert into s.t as x (a, b[1]) values (1, 2) returning *") else {
        panic!()
    };
    assert_eq!(i.relation.alias.as_ref().unwrap().aliasname, "x");
    assert_eq!(i.cols.len(), 2);
    assert_eq!(i.cols[1].indirection.len(), 1);
    assert!(i.returning_clause.is_some());
    let Stmt::Update(u) = one("update t set set = 1 where a") else {
        panic!()
    };
    assert!(u.relation.alias.is_none());
    let Stmt::Create(c) = one(
        "create temp table if not exists t (a int not null default 1, b text collate \"C\", \
         constraint pk primary key (a, b))",
    ) else {
        panic!()
    };
    assert!(c.if_not_exists);
    assert_eq!(c.relation.relpersistence, RELPERSISTENCE_TEMP);
    let TableElt::ColumnDef(a) = &c.table_elts[0] else {
        panic!()
    };
    let kinds: Vec<_> = a.constraints.iter().map(|c| c.contype).collect();
    assert_eq!(kinds, [ConstrType::NotNull, ConstrType::Default]);
    assert!(a.constraints[0].is_enforced && !a.constraints[1].is_enforced);
    let TableElt::ColumnDef(b) = &c.table_elts[1] else {
        panic!()
    };
    assert_eq!(b.coll_clause.as_ref().unwrap().collname, ["C"]);
    let TableElt::Constraint(pk) = &c.table_elts[2] else {
        panic!()
    };
    assert_eq!(
        (pk.conname.as_deref(), pk.keys.len(), pk.location),
        (Some("pk"), 2, 81)
    );
    let Stmt::Drop(d) = one("drop table if exists a, b.c cascade") else {
        panic!()
    };
    let s = |v: &[&str]| Node::List(v.iter().map(|s| Node::String(s.to_string())).collect());
    assert_eq!(d.objects, [s(&["a"]), s(&["b", "c"])]);
    assert!(d.missing_ok && d.behavior == DropBehavior::Cascade);
    let Stmt::Transaction(t) = one("begin isolation level repeatable read read only") else {
        panic!()
    };
    let names: Vec<_> = t.options.iter().map(|o| o.defname.as_str()).collect();
    assert_eq!(names, ["transaction_isolation", "transaction_read_only"]);
    let Stmt::VariableSet(v) = one("set local search_path to a, 'b', 1.5") else {
        panic!()
    };
    assert!(v.is_local);
    assert_eq!(
        (v.kind, v.location, v.args.len()),
        (VariableSetKind::Value, 25, 3)
    );
    let Stmt::VariableSet(v) = one("set time zone default") else {
        panic!()
    };
    assert_eq!(v.kind, VariableSetKind::Default);
    let Stmt::VariableSet(v) = one("reset all") else {
        panic!()
    };
    assert_eq!(v.kind, VariableSetKind::ResetAll);
    let Stmt::VariableShow(v) = one("show transaction isolation level") else {
        panic!()
    };
    assert_eq!(v.name, "transaction_isolation");
}

#[test]
fn multi_statement_locations() {
    let v = parse("  select 1;; select 2 ;").unwrap();
    let spans: Vec<_> = v.iter().map(|s| (s.stmt_location, s.stmt_len)).collect();
    assert_eq!(spans, [(2, 8), (13, 9)]);
    let v = parse("select 1; select 2").unwrap();
    assert_eq!(v[1].stmt_len, 0);
    assert!(parse("").unwrap().is_empty());
    assert!(parse(" ; ;").unwrap().is_empty());
}

#[test]
fn grammar_action_errors() {
    let e = parse("select 1 limit 1, 2").unwrap_err();
    assert_eq!(
        e.hint.clone().map(|h| h.render()).as_deref(),
        Some("Use separate LIMIT and OFFSET clauses.")
    );
    assert_eq!(
        err("(select 1 order by 1) order by 1"),
        ("multiple ORDER BY clauses not allowed".into(), 32)
    );
    assert_eq!(
        err("select a.*.b from t"),
        ("improper use of \"*\" at or near \"from\"".into(), 14)
    );
    assert_eq!(
        err("select f(a := 1) 'x'"),
        ("type modifier cannot have parameter name".into(), 10)
    );
    assert_eq!(
        err("select f(1 order by 1) 'x'"),
        ("type modifier cannot have ORDER BY".into(), 12)
    );
    let e = parse("select x::float(0)").unwrap_err();
    assert_eq!(e.code, errors::sqlstate::INVALID_PARAMETER_VALUE);
    assert_eq!(
        err("create table t (a int collate \"C\" collate \"D\")"),
        ("multiple COLLATE clauses not allowed".into(), 35)
    );
    assert_eq!(
        err("select * from a.b.c.d"),
        (
            "improper qualified name (too many dotted names): a.b.c.d".into(),
            15
        )
    );
}

#[test]
fn notices() {
    let mut notices = Vec::new();
    let long = "x".repeat(70);
    let sql = format!("create global temp table {long} (a int); select 1 2");
    assert!(raw_parser(&sql, LexerOptions::default(), &mut notices).is_err());
    assert_eq!(notices.len(), 2);
    assert_eq!(notices[0].severity, Severity::Warning);
    assert_eq!(
        notices[0].message.render(),
        "GLOBAL is deprecated in temporary table creation"
    );
    assert_eq!(notices[0].position, Some(8));
    assert_eq!(notices[1].severity, Severity::Notice);
}

/// gram.y desugaring of the newer constructs (values checked against stock's
/// debug_print_raw_parse output; tools/tree_check.py does this wholesale).
#[test]
fn desugaring_breadth() {
    // Window frame bits: ROWS BETWEEN 1 PRECEDING AND CURRENT ROW EXCLUDE TIES.
    let s = select(
        "select sum(x) over (partition by y order by z rows between 1 preceding and current row exclude ties) from t",
    );
    let Some(Node::FuncCall(f)) = &s.target_list[0].val else {
        panic!()
    };
    let w = f.over.as_ref().unwrap();
    assert_eq!((w.frame_options, w.location), (134165, 19));
    assert!(w.start_offset.is_some() && w.end_offset.is_none());

    // CREATE RECURSIVE VIEW becomes WITH RECURSIVE ... SELECT cols FROM name.
    let Stmt::View(v) = one("create recursive view rv (n) as select 1") else {
        panic!()
    };
    let Stmt::Select(q) = &*v.query else { panic!() };
    let w = q.with_clause.as_ref().unwrap();
    assert!(w.recursive && w.ctes[0].ctename == "rv" && w.ctes[0].aliascolnames == ["n"]);
    assert_eq!(q.target_list.len(), 1);

    // UPDATE ... SET (a, b) = row: one MultiAssignRef per column.
    let Stmt::Update(u) = one("update t set (a, b) = (1, 2)") else {
        panic!()
    };
    let refs: Vec<_> = u
        .target_list
        .iter()
        .map(|t| match &t.val {
            Some(Node::MultiAssignRef(m)) => (m.colno, m.ncolumns),
            _ => panic!(),
        })
        .collect();
    assert_eq!(refs, [(1, 2), (2, 2)]);

    // row OVERLAPS row is pg_catalog.overlaps(...) in SQL syntax.
    match expr("(1, 2) overlaps (3, 4)") {
        Node::FuncCall(f) => {
            assert_eq!(f.funcname, ["pg_catalog", "overlaps"]);
            assert_eq!(
                (f.args.len(), f.funcformat, f.location),
                (4, CoercionForm::SqlSyntax, 14)
            );
        }
        n => panic!("{n:?}"),
    }
    // IS NOT JSON: NOT over the predicate, both at the expression start.
    match expr("x is not json object with unique") {
        Node::BoolExpr(b) => {
            assert_eq!((b.boolop, b.location), (BoolExprType::Not, 7));
            let Node::JsonIsPredicate(p) = &b.args[0] else {
                panic!()
            };
            assert!(p.unique_keys && p.item_type == JsonValueType::Object);
        }
        n => panic!("{n:?}"),
    }

    // RETURNS TABLE: TABLE parameters and SETOF of the single column type.
    let Stmt::CreateFunction(f) =
        one("create function f(a int) returns table (b text) language sql as 'x'")
    else {
        panic!()
    };
    let modes: Vec<_> = f.parameters.iter().map(|p| p.mode).collect();
    assert_eq!(
        modes,
        [FunctionParameterMode::Default, FunctionParameterMode::Table]
    );
    let rt = f.return_type.as_ref().unwrap();
    assert!(rt.setof && rt.names == ["text"]);
    let names: Vec<_> = f.options.iter().map(|o| o.defname.as_str()).collect();
    assert_eq!(names, ["language", "as"]);

    // Options without a value have no arg.
    let Stmt::Vacuum(v) = one("vacuum (verbose, parallel 2) t") else {
        panic!()
    };
    assert_eq!(v.options[0].arg, None);
    assert_eq!(v.options[1].arg, Some(Node::Integer(2)));

    // CREATE INDEX defaults to btree.
    let Stmt::Index(i) = one("create index on t (a)") else {
        panic!()
    };
    assert_eq!(
        (i.idxname.as_deref(), i.access_method.as_deref()),
        (None, Some("btree"))
    );

    // DROP FUNCTION takes signatures; COMMENT ON CONSTRAINT appends the name.
    let Stmt::Drop(d) = one("drop function f(int), g") else {
        panic!()
    };
    let Node::ObjectWithArgs(g) = &d.objects[1] else {
        panic!()
    };
    assert!(g.args_unspecified);
    let Stmt::Comment(c) = one("comment on constraint c on s.t is null") else {
        panic!()
    };
    let n = |v: &[&str]| Node::List(v.iter().map(|s| Node::String(s.to_string())).collect());
    assert_eq!(
        (c.objtype, &c.object, &c.comment),
        (ObjectType::Tabconstraint, &n(&["s", "t", "c"]), &None)
    );

    // BEGIN ATOMIC bodies are a one-element list of statement lists.
    let Stmt::CreateFunction(f) =
        one("create function f() returns int language sql begin atomic select 1; ; select 2; end")
    else {
        panic!()
    };
    let Some(Node::List(outer)) = &f.sql_body else {
        panic!()
    };
    let Node::List(stmts) = &outer[0] else {
        panic!()
    };
    assert_eq!((outer.len(), stmts.len()), (1, 2));
}
