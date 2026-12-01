//! The non-default raw_parser modes (type names, PL/pgSQL expressions and
//! assignments).

use parser::ast::Stmt;
use parser::{RawParseMode as M, raw_parse_type_name, raw_parser_mode};

fn parse(sql: &str, mode: M) -> Result<Vec<parser::ast::RawStmt>, String> {
    raw_parser_mode(sql, mode, Default::default(), &mut Vec::new())
        .map_err(|e| format!("{} at {:?}", e.message.render(), e.position))
}

#[test]
fn modes() {
    let r = parse("a + 1", M::PlpgsqlExpr).unwrap();
    let Stmt::Select(s) = &r[0].stmt else {
        panic!()
    };
    assert_eq!(s.target_list.len(), 1);
    let r = parse(
        "count(*) from t where x > 1 order by 1 limit 2",
        M::PlpgsqlExpr,
    )
    .unwrap();
    let Stmt::Select(s) = &r[0].stmt else {
        panic!()
    };
    assert_eq!(s.from_clause.len(), 1);
    assert!(s.limit_count.is_some());
    assert_eq!(
        parse("1 2", M::PlpgsqlExpr).unwrap_err(),
        "syntax error at or near \"2\" at Some(3)"
    );
    assert_eq!(
        parse("1 into x", M::PlpgsqlExpr).unwrap_err(),
        "syntax error at or near \"into\" at Some(3)"
    );
    let r = parse("x[1] := 2", M::PlpgsqlAssign1).unwrap();
    let Stmt::PLAssign(a) = &r[0].stmt else {
        panic!()
    };
    assert_eq!(
        (a.name.as_str(), a.nnames, a.indirection.len()),
        ("x", 1, 1)
    );
    let r = parse("r.f = 2", M::PlpgsqlAssign2).unwrap();
    let Stmt::PLAssign(a) = &r[0].stmt else {
        panic!()
    };
    assert_eq!((a.name.as_str(), a.nnames), ("r", 2));
    assert_eq!(
        parse("x 2", M::PlpgsqlAssign1).unwrap_err(),
        "syntax error at or near \"2\" at Some(3)"
    );
    let t = raw_parse_type_name("numeric(10,2)[]", Default::default()).unwrap();
    assert_eq!(t.array_bounds, vec![-1]);
    assert!(raw_parse_type_name("int int", Default::default()).is_err());
}
