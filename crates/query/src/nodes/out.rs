//! `nodeToString` for expressions: src/backend/nodes/outfuncs.c and the
//! generated `outfuncs.funcs.c` (field order). Locations are written as -1,
//! like `nodeToString` (only `nodeToStringWithLocations` keeps them), so
//! the text is what stock stores in `pg_attrdef.adbin` & co.

use super::*;
use std::fmt::Write;

/// `nodeToString` of one expression.
pub fn node_to_string(e: &Expr) -> String {
    let mut s = String::new();
    node(&mut s, e);
    s
}

/// `nodeToString` of a list of expressions (`pg_proc.proargdefaults`).
pub fn list_to_string(l: &[Expr]) -> String {
    let mut s = String::new();
    list(&mut s, l, node);
    s
}

/// `_outList` (a NIL list is `<>`).
fn list<T>(s: &mut String, l: &[T], f: fn(&mut String, &T)) {
    if l.is_empty() {
        s.push_str("<>");
        return;
    }
    s.push('(');
    for (i, e) in l.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        f(s, e);
    }
    s.push(')');
}

fn opt(s: &mut String, e: Option<&Expr>) {
    match e {
        Some(e) => node(s, e),
        None => s.push_str("<>"),
    }
}

/// `outToken`: a string with read.c's special characters backslashed.
fn token(s: &mut String, t: &str) {
    if t.is_empty() {
        s.push_str("\"\"");
        return;
    }
    let b = t.as_bytes();
    if matches!(b[0], b'<' | b'"' | b'0'..=b'9')
        || (matches!(b[0], b'+' | b'-') && matches!(b.get(1), Some(b'0'..=b'9' | b'.')))
    {
        s.push('\\');
    }
    for c in t.chars() {
        if matches!(c, ' ' | '\n' | '\t' | '(' | ')' | '{' | '}' | '\\') {
            s.push('\\');
        }
        s.push(c);
    }
}

fn b(v: bool) -> &'static str {
    if v { "true" } else { "false" }
}

/// `outDatum` for a by-value word. Upstream prints the whole `Datum`
/// (8 bytes), which C sign-extends for signed types narrower than 8 bytes.
// ponytail: signedness by type OID for the built-in types; a user type
// whose input function uses Int32GetDatum would print zero-extended.
fn byval_word(consttype: Oid, len: i16, w: u64) -> u64 {
    const DATE: Oid = 1082;
    let signed = matches!(
        consttype,
        types::typoid::INT2
            | types::typoid::INT4
            | types::typoid::FLOAT4
            | types::typoid::CHAR
            | DATE
    );
    match (signed, len) {
        (true, 1) => w as i8 as i64 as u64,
        (true, 2) => w as i16 as i64 as u64,
        (true, 4) => w as i32 as i64 as u64,
        _ => w,
    }
}

/// `outDatum`: `len [ b b ... ]`, bytes as signed chars (as stock prints
/// them on platforms with signed `char`: x86-64, Apple arm64).
fn datum(s: &mut String, c: &Const, d: &Datum) {
    let bytes: Vec<u8> = match d {
        Datum::ByVal(w) => byval_word(c.consttype, c.constlen, *w)
            .to_le_bytes()
            .to_vec(),
        Datum::ByRef(p) => match c.constlen {
            -1 => {
                let mut v = ((p.len() as u32 + 4) << 2).to_le_bytes().to_vec();
                v.extend_from_slice(p);
                v
            }
            -2 => {
                let mut v = p.to_vec();
                v.push(0);
                v
            }
            _ => p.to_vec(),
        },
    };
    let len = match d {
        Datum::ByVal(_) => c.constlen as usize,
        Datum::ByRef(_) => bytes.len(),
    };
    let _ = write!(s, "{len} [ ");
    for x in bytes {
        let _ = write!(s, "{} ", x as i8);
    }
    s.push(']');
}

fn case_when(s: &mut String, w: &CaseWhen) {
    s.push_str("{CASEWHEN :expr ");
    node(s, &w.expr);
    s.push_str(" :result ");
    node(s, &w.result);
    s.push_str(" :location -1}");
}

/// `outNode` for an expression.
fn node(s: &mut String, e: &Expr) {
    macro_rules! w {
        ($($arg:tt)*) => { let _ = write!(s, $($arg)*); };
    }
    match e {
        Expr::Var(v) => {
            w!(
                "{{VAR :varno {0} :varattno {1} :vartype {2} :vartypmod {3} :varcollid {4} \
                 :varnullingrels (b) :varlevelsup 0 :varreturningtype 0 :varnosyn {0} \
                 :varattnosyn {1} :location -1}}",
                v.varno,
                v.varattno,
                v.vartype,
                v.vartypmod,
                v.varcollid
            );
        }
        Expr::Const(c) => {
            let byval = match &c.value {
                Some(d) => matches!(d, Datum::ByVal(_)),
                None => matches!(c.constlen, 1 | 2 | 4 | 8),
            };
            w!(
                "{{CONST :consttype {} :consttypmod {} :constcollid {} :constlen {} \
                 :constbyval {} :constisnull {} :location -1 :constvalue ",
                c.consttype,
                c.consttypmod,
                c.constcollid,
                c.constlen,
                b(byval),
                b(c.value.is_none())
            );
            match &c.value {
                Some(d) => datum(s, c, d),
                None => s.push_str("<>"),
            }
            s.push('}');
        }
        Expr::Func(f) => {
            w!(
                "{{FUNCEXPR :funcid {} :funcresulttype {} :funcretset {} :funcvariadic {} \
                 :funcformat {} :funccollid {} :inputcollid {} :args ",
                f.funcid,
                f.funcresulttype,
                b(f.funcretset),
                b(f.funcvariadic),
                f.funcformat as i32,
                f.funccollid,
                f.inputcollid
            );
            list(s, &f.args, node);
            s.push_str(" :location -1}");
        }
        Expr::NamedArg(n) => {
            s.push_str("{NAMEDARGEXPR :arg ");
            node(s, &n.arg);
            s.push_str(" :name ");
            token(s, &n.name);
            w!(" :argnumber {} :location -1}}", n.argnumber);
        }
        Expr::Op(o) => {
            let tag = match o.kind {
                OpKind::Op => "OPEXPR",
                OpKind::Distinct => "DISTINCTEXPR",
                OpKind::NullIf => "NULLIFEXPR",
            };
            w!(
                "{{{tag} :opno {} :opfuncid {} :opresulttype {} :opretset {} :opcollid {} \
                 :inputcollid {} :args ",
                o.opno,
                o.opfuncid,
                o.opresulttype,
                b(o.opretset),
                o.opcollid,
                o.inputcollid
            );
            list(s, &o.args, node);
            s.push_str(" :location -1}");
        }
        Expr::ScalarArrayOp(o) => {
            w!(
                "{{SCALARARRAYOPEXPR :opno {} :opfuncid {} :hashfuncid 0 :negfuncid 0 \
                 :useOr {} :inputcollid {} :args ",
                o.opno,
                o.opfuncid,
                b(o.use_or),
                o.inputcollid
            );
            list(s, &o.args, node);
            s.push_str(" :location -1}");
        }
        Expr::Bool(x) => {
            let op = match x.boolop {
                BoolExprType::And => "and",
                BoolExprType::Or => "or",
                BoolExprType::Not => "not",
            };
            w!("{{BOOLEXPR :boolop {op} :args ");
            list(s, &x.args, node);
            s.push_str(" :location -1}");
        }
        Expr::Relabel(r) => {
            s.push_str("{RELABELTYPE :arg ");
            node(s, &r.arg);
            w!(
                " :resulttype {} :resulttypmod {} :resultcollid {} :relabelformat {} :location -1}}",
                r.resulttype,
                r.resulttypmod,
                r.resultcollid,
                r.relabelformat as i32
            );
        }
        Expr::CoerceViaIO(c) => {
            s.push_str("{COERCEVIAIO :arg ");
            node(s, &c.arg);
            w!(
                " :resulttype {} :resultcollid {} :coerceformat {} :location -1}}",
                c.resulttype,
                c.resultcollid,
                c.coerceformat as i32
            );
        }
        Expr::ArrayCoerce(c) => {
            s.push_str("{ARRAYCOERCEEXPR :arg ");
            node(s, &c.arg);
            s.push_str(" :elemexpr ");
            node(s, &c.elemexpr);
            w!(
                " :resulttype {} :resulttypmod {} :resultcollid {} :coerceformat {} :location -1}}",
                c.resulttype,
                c.resulttypmod,
                c.resultcollid,
                c.coerceformat as i32
            );
        }
        Expr::Case(c) => {
            w!(
                "{{CASEEXPR :casetype {} :casecollid {} :arg ",
                c.casetype,
                c.casecollid
            );
            opt(s, c.arg.as_deref());
            s.push_str(" :args ");
            list(s, &c.args, case_when);
            s.push_str(" :defresult ");
            node(s, &c.defresult);
            s.push_str(" :location -1}");
        }
        Expr::CaseTest(c) => {
            w!(
                "{{CASETESTEXPR :typeId {} :typeMod {} :collation {}}}",
                c.type_id,
                c.type_mod,
                c.collation
            );
        }
        Expr::Coalesce(c) => {
            w!(
                "{{COALESCEEXPR :coalescetype {} :coalescecollid {} :args ",
                c.coalescetype,
                c.coalescecollid
            );
            list(s, &c.args, node);
            s.push_str(" :location -1}");
        }
        Expr::MinMax(m) => {
            w!(
                "{{MINMAXEXPR :minmaxtype {} :minmaxcollid {} :inputcollid {} :op {} :args ",
                m.minmaxtype,
                m.minmaxcollid,
                m.inputcollid,
                m.op as i32
            );
            list(s, &m.args, node);
            s.push_str(" :location -1}");
        }
        Expr::Array(a) => {
            w!(
                "{{ARRAYEXPR :array_typeid {} :array_collid {} :element_typeid {} :elements ",
                a.array_typeid,
                a.array_collid,
                a.element_typeid
            );
            list(s, &a.elements, node);
            w!(
                " :multidims {} :list_start -1 :list_end -1 :location -1}}",
                b(a.multidims)
            );
        }
        Expr::SubscriptingRef(r) => {
            w!(
                "{{SUBSCRIPTINGREF :refcontainertype {} :refelemtype {} :refrestype {} \
                 :reftypmod {} :refcollid {} :refupperindexpr ",
                r.refcontainertype,
                r.refelemtype,
                r.refrestype,
                r.reftypmod,
                r.refcollid
            );
            list(s, &r.refupperindexpr, |s, e| opt(s, e.as_ref()));
            s.push_str(" :reflowerindexpr ");
            list(s, &r.reflowerindexpr, |s, e| opt(s, e.as_ref()));
            s.push_str(" :refexpr ");
            node(s, &r.refexpr);
            s.push_str(" :refassgnexpr ");
            opt(s, r.refassgnexpr.as_ref());
            s.push('}');
        }
        Expr::NullTest(n) => {
            s.push_str("{NULLTEST :arg ");
            node(s, &n.arg);
            w!(
                " :nulltesttype {} :argisrow {} :location -1}}",
                n.nulltesttype as i32,
                b(n.argisrow)
            );
        }
        Expr::BooleanTest(n) => {
            s.push_str("{BOOLEANTEST :arg ");
            node(s, &n.arg);
            w!(" :booltesttype {} :location -1}}", n.booltesttype as i32);
        }
        Expr::CoerceToDomain(c) => {
            s.push_str("{COERCETODOMAIN :arg ");
            node(s, &c.arg);
            w!(
                " :resulttype {} :resulttypmod {} :resultcollid {} :coercionformat {} :location -1}}",
                c.resulttype,
                c.resulttypmod,
                c.resultcollid,
                c.coercionformat as i32
            );
        }
        Expr::CoerceToDomainValue(c) => {
            w!(
                "{{COERCETODOMAINVALUE :typeId {} :typeMod {} :collation {} :location -1}}",
                c.type_id,
                c.type_mod,
                c.collation
            );
        }
        Expr::SqlValueFunction(f) => {
            w!(
                "{{SQLVALUEFUNCTION :op {} :type {} :typmod {} :location -1}}",
                f.op as i32,
                f.typ,
                f.typmod
            );
        }
        Expr::NextValue(n) => {
            w!("{{NEXTVALUEEXPR :seqid {} :typeId {}}}", n.seqid, n.type_id);
        }
        Expr::Param(p) => param(s, p),
        // Rejected wherever an expression is stored (DEFAULT, CHECK).
        Expr::Aggref(_) | Expr::WindowFunc(_) | Expr::SubLink(_) | Expr::SubPlan(_) => {
            unreachable!("aggregates and subqueries are not stored yet")
        }
    }
}

/// `{PARAM ...}`.
fn param(s: &mut String, p: &Param) {
    let kind = match p.paramkind {
        ParamKind::Extern => 0,
        ParamKind::Exec => 1,
        ParamKind::Sublink => 2,
    };
    let _ = write!(
        s,
        "{{PARAM :paramkind {kind} :paramid {} :paramtype {} :paramtypmod {} :paramcollid {} \
         :location -1}}",
        p.paramid, p.paramtype, p.paramtypmod, p.paramcollid
    );
}

fn target_entry(s: &mut String, t: &TargetEntry) {
    s.push_str("{TARGETENTRY :expr ");
    node(s, &t.expr);
    let _ = write!(s, " :resno {} :resname ", t.resno);
    match &t.resname {
        Some(n) => token(s, n),
        None => s.push_str("<>"),
    }
    let _ = write!(
        s,
        " :ressortgroupref {} :resorigtbl {} :resorigcol {} :resjunk {}}}",
        t.ressortgroupref,
        t.resorigtbl,
        t.resorigcol,
        b(t.resjunk)
    );
}

/// `outBitmapset` of attribute numbers offset by
/// `FirstLowInvalidHeapAttributeNumber` (-7).
fn cols(s: &mut String, attnos: &[i16]) {
    s.push_str("(b");
    for a in attnos {
        let _ = write!(s, " {}", *a as i32 + 7);
    }
    s.push(')');
}

fn alias(s: &mut String, a: &Alias) {
    s.push_str("{ALIAS :aliasname ");
    token(s, &a.aliasname);
    s.push_str(" :colnames ");
    if a.colnames.is_empty() {
        s.push_str("<>");
    } else {
        s.push('(');
        for (i, c) in a.colnames.iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            // String nodes print quoted (`outNode` of a String).
            s.push('"');
            for ch in c.chars() {
                if ch == '"' || ch == '\\' {
                    s.push('\\');
                }
                s.push(ch);
            }
            s.push('"');
        }
        s.push(')');
    }
    s.push('}');
}

/// Why a query can't be stored in `pg_proc.prosqlbody` yet.
fn unstorable(what: &'static str) -> errors::PgError {
    // Our own msgid: stock stores any query.
    errors::error!(
        errors::sqlstate::FEATURE_NOT_SUPPORTED,
        "SQL function bodies with %s are not supported yet",
        what
    )
}

/// `nodeToString` of a Query of a SQL-standard function body (`RETURN`
/// if `is_return`). Only SELECTs over plain tables (no joins, grouping,
/// set operations, WITH, sublinks or aggregates) can be written yet.
pub fn query_to_string(
    cat: &catalog::CatalogSnapshot,
    q: &Query,
    is_return: bool,
) -> errors::Result<String> {
    macro_rules! w {
        ($s:expr, $($arg:tt)*) => { let _ = write!($s, $($arg)*); };
    }
    // INSERT: the caller checked it has the shape stock stores (one VALUES
    // row naming every column in order, so no defaults were filled in).
    let insert = q.command_type == CmdType::Insert;
    if !insert && q.command_type != CmdType::Select {
        return Err(unstorable("UPDATE or DELETE"));
    }
    if insert && (q.rtable.len() != 1 || q.result_relation != 1 || !q.jointree.fromlist.is_empty())
    {
        return Err(unstorable("INSERT ... SELECT or multi-row VALUES"));
    }
    if !q.group_clause.is_empty() || q.having_qual.is_some() || q.has_aggs {
        return Err(unstorable("aggregates or GROUP BY"));
    }
    if !q.distinct_clause.is_empty() || q.set_operations.is_some() || !q.cte_list.is_empty() {
        return Err(unstorable("DISTINCT, set operations or WITH"));
    }
    if q.has_window_funcs {
        return Err(unstorable("window functions"));
    }
    let mut sublinks = false;
    walk_query(q, 0, &mut |e, _| {
        sublinks |= matches!(e, Expr::SubLink(_) | Expr::SubPlan(_) | Expr::Aggref(_));
        true
    });
    if sublinks {
        return Err(unstorable("subqueries"));
    }
    if q.jointree
        .fromlist
        .iter()
        .any(|j| !matches!(j, JoinNode::Rel(_)))
    {
        return Err(unstorable("joins"));
    }
    let tsrfs = q.target_list.iter().any(|t| {
        let mut f = false;
        walk_expr(&t.expr, 0, &mut |e, _| {
            f |= matches!(e, Expr::Func(fe) if fe.funcretset);
            true
        });
        f
    });
    // The columns each relation reads (markVarForSelectPriv).
    let mut selected: Vec<Vec<i16>> = vec![Vec::new(); q.rtable.len()];
    for e in q.exprs() {
        walk_expr(e, 0, &mut |e, depth| {
            if let Expr::Var(v) = e
                && v.varlevelsup == depth
                && let Some(c) = selected.get_mut(v.varno - 1)
            {
                c.push(v.varattno);
            }
            true
        });
    }
    let mut s = String::new();
    w!(
        s,
        "{{QUERY :commandType {} :querySource 0 :canSetTag true :utilityStmt <> \
         :resultRelation {} :hasAggs false :hasWindowFuncs false :hasTargetSRFs {} \
         :hasSubLinks false :hasDistinctOn false :hasRecursive false :hasModifyingCTE false \
         :hasForUpdate false :hasRowSecurity false :hasGroupRTE false :isReturn {} \
         :cteList <> :rtable ",
        if insert { 3 } else { 1 },
        q.result_relation,
        b(tsrfs),
        b(is_return)
    );
    let mut perms = String::new();
    if q.rtable.is_empty() {
        s.push_str("<>");
        perms.push_str("<>");
    } else {
        s.push('(');
        perms.push('(');
        for (i, rte) in q.rtable.iter().enumerate() {
            let RteKind::Relation {
                relid,
                relkind,
                inh,
            } = &rte.kind
            else {
                return Err(unstorable("FROM items other than tables"));
            };
            if i > 0 {
                s.push(' ');
                perms.push(' ');
            }
            s.push_str("{RANGETBLENTRY :alias ");
            match &rte.alias {
                Some(a) => alias(&mut s, a),
                None => s.push_str("<>"),
            }
            s.push_str(" :eref ");
            alias(&mut s, &rte.eref);
            w!(
                s,
                " :rtekind 0 :relid {relid} :inh {} :relkind {} :rellockmode {} \
                 :perminfoindex {} :tablesample <> :lateral false :inFromCl {} \
                 :securityQuals <>}}",
                b(*inh),
                *relkind as char,
                if insert { 3 } else { 1 },
                i + 1,
                b(!insert)
            );
            let c = &mut selected[i];
            c.sort_unstable();
            c.dedup();
            // ACL_INSERT 1, ACL_SELECT 2.
            let required = if insert {
                1 | if c.is_empty() { 0 } else { 2 }
            } else {
                2
            };
            w!(
                perms,
                "{{RTEPERMISSIONINFO :relid {relid} :inh {} :requiredPerms {required} \
                 :checkAsUser 0 :selectedCols ",
                b(*inh)
            );
            cols(&mut perms, c);
            perms.push_str(" :insertedCols ");
            let ins: Vec<i16> = if insert {
                q.target_list.iter().map(|t| t.resno).collect()
            } else {
                Vec::new()
            };
            cols(&mut perms, &ins);
            perms.push_str(" :updatedCols (b)}");
        }
        s.push(')');
        perms.push(')');
    }
    w!(s, " :rteperminfos {perms} :jointree {{FROMEXPR :fromlist ");
    if q.jointree.fromlist.is_empty() {
        s.push_str("<>");
    } else {
        s.push('(');
        for (i, j) in q.jointree.fromlist.iter().enumerate() {
            if let JoinNode::Rel(r) = j {
                if i > 0 {
                    s.push(' ');
                }
                w!(s, "{{RANGETBLREF :rtindex {r}}}");
            }
        }
        s.push(')');
    }
    s.push_str(" :quals ");
    opt(&mut s, q.jointree.quals.as_ref());
    s.push_str("} :mergeActionList <> :mergeTargetRelation 0 :mergeJoinCondition <> :targetList ");
    list(&mut s, &q.target_list, target_entry);
    if q.returning_list.is_empty() {
        s.push_str(" :override 0 :onConflict <> :returningOldAlias <> :returningNewAlias <> :returningList <>");
    } else {
        s.push_str(" :override 0 :onConflict <> :returningOldAlias old :returningNewAlias new :returningList ");
        list(&mut s, &q.returning_list, target_entry);
    }
    s.push_str(
        " :groupClause <> :groupDistinct false :groupingSets <> \
         :havingQual <> :windowClause <> :distinctClause <> :sortClause ",
    );
    if q.sort_clause.is_empty() {
        s.push_str("<>");
    } else {
        s.push('(');
        for (i, c) in q.sort_clause.iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            // A `>` operator sorts in reverse (btree strategy 5).
            let reverse = cat
                .amops_of(c.sortop)
                .any(|a| a.amopmethod == 403 && a.amopstrategy == 5);
            let hashable = cat.oper(c.eqop).is_some_and(|o| o.oprcanhash);
            w!(
                s,
                "{{SORTGROUPCLAUSE :tleSortGroupRef {} :eqop {} :sortop {} :reverse_sort {} \
                 :nulls_first {} :hashable {}}}",
                c.tle_sort_group_ref,
                c.eqop,
                c.sortop,
                b(reverse),
                b(c.nulls_first),
                b(hashable)
            );
        }
        s.push(')');
    }
    s.push_str(" :limitOffset ");
    opt(&mut s, q.limit_offset.as_ref());
    s.push_str(" :limitCount ");
    opt(&mut s, q.limit_count.as_ref());
    s.push_str(
        " :limitOption 0 :rowMarks <> :setOperations <> :constraintDeps <> \
         :withCheckOptions <> :stmt_location -1 :stmt_len -1}",
    );
    Ok(s)
}

/// `nodeToString(list_make1(queries))`: a BEGIN ATOMIC body.
pub fn body_to_string(cat: &catalog::CatalogSnapshot, qs: &[Query]) -> errors::Result<String> {
    if qs.is_empty() {
        return Ok("(<>)".into());
    }
    let mut parts = Vec::new();
    for q in qs {
        parts.push(query_to_string(cat, q, false)?);
    }
    Ok(format!("(({}))", parts.join(" ")))
}
