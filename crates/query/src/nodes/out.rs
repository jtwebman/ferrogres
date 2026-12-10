//! `nodeToString` for expressions: src/backend/nodes/outfuncs.c and the
//! generated `outfuncs.funcs.c` (field order). Locations are written as -1,
//! like `nodeToString` (only `nodeToStringWithLocations` keeps them), so
//! the text is what stock stores in `pg_attrdef.adbin` & co.

use super::*;
use parser::ast::JoinType;
use std::fmt::Write;

/// The text being written, and what Vars need to know of where they are:
/// per query level (outermost first), the outer joins that null each
/// range table entry's columns at the current point (`varnullingrels`).
#[derive(Default)]
pub(crate) struct Out<'a> {
    cat: Option<&'a catalog::CatalogSnapshot>,
    s: String,
    levels: Vec<Vec<Vec<usize>>>,
    /// The GROUP entries' columns that grouping sets null: (level index,
    /// its rtindex, the attnos), innermost last.
    gnull: Vec<(usize, usize, Vec<i16>)>,
    /// Writing a rule's actions: their OLD and NEW entries aren't in FROM.
    rule: bool,
    /// Columns of the next query's entries read elsewhere (a NOTHING
    /// action shares its parse state with the rule's WHERE).
    extra_selected: Vec<(usize, i16)>,
    /// Writing a view's or rule's queries: a table's whole-row reference
    /// goes back to the whole-row Var it was, like stock stores it (the
    /// reader expands it to the relation's columns of the day,
    /// `rewrite::expand_whole_row_vars`).
    whole_row_vars: bool,
}

impl std::ops::Deref for Out<'_> {
    type Target = String;
    fn deref(&self) -> &String {
        &self.s
    }
}

impl std::ops::DerefMut for Out<'_> {
    fn deref_mut(&mut self) -> &mut String {
        &mut self.s
    }
}

impl Out<'_> {
    fn nulling(&self, v: &Var) -> &[usize] {
        let l = self.levels.len().checked_sub(1 + v.varlevelsup as usize);
        l.and_then(|l| self.levels[l].get(v.varno))
            .map_or(&[], |n| &n[..])
    }
}

/// `nodeToString` of one expression.
pub fn node_to_string(e: &Expr) -> String {
    let mut s = Out::default();
    node(&mut s, e);
    s.s
}

/// [`node_to_string`] with the catalogs at hand (for SubLink operator
/// names).
pub fn node_to_string_cat(cat: &catalog::CatalogSnapshot, e: &Expr) -> String {
    let mut s = Out {
        cat: Some(cat),
        ..Out::default()
    };
    node(&mut s, e);
    s.s
}

/// `nodeToString` of a partition bound (`pg_class.relpartbound`).
pub fn partbound_to_string(b: &PartitionBoundSpec) -> String {
    let mut s = Out::default();
    let _ = write!(
        s,
        "{{PARTITIONBOUNDSPEC :strategy {} :is_default {} :modulus {} :remainder {} :listdatums ",
        b.strategy as char, b.is_default, b.modulus, b.remainder
    );
    list(&mut s, &b.listdatums, |s, c| {
        node(s, &Expr::Const(c.clone()))
    });
    let datum = |s: &mut Out, d: &PartitionRangeDatum| {
        let _ = write!(s, "{{PARTITIONRANGEDATUM :kind {} :value ", d.kind);
        match &d.value {
            Some(c) => node(s, &Expr::Const(c.clone())),
            None => s.push_str("<>"),
        }
        s.push_str(" :location -1}");
    };
    s.push_str(" :lowerdatums ");
    list(&mut s, &b.lowerdatums, datum);
    s.push_str(" :upperdatums ");
    list(&mut s, &b.upperdatums, datum);
    s.push_str(" :location -1}");
    s.s
}

/// `nodeToString` of a list of expressions (`pg_proc.proargdefaults`).
pub fn list_to_string(l: &[Expr]) -> String {
    let mut s = Out::default();
    list(&mut s, l, node);
    s.s
}

/// `_outList` (a NIL list is `<>`).
fn list<T>(s: &mut Out, l: &[T], f: impl Fn(&mut Out, &T)) {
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

fn json_format(s: &mut Out, f: &parser::ast::JsonFormat) {
    use std::fmt::Write;
    let _ = write!(
        s,
        "{{JSONFORMAT :format_type {} :encoding {} :location -1}}",
        f.format_type as i32, f.encoding as i32
    );
}

fn json_behavior(s: &mut Out, b: Option<&JsonBehavior>) {
    let Some(b) = b else {
        s.push_str("<>");
        return;
    };
    s.push_str("{JSONBEHAVIOR :btype ");
    s.push_str(&(b.btype as i32).to_string());
    s.push_str(" :expr ");
    opt(s, b.expr.as_ref());
    s.push_str(&format!(" :coerce {} :location -1}}", b.coerce));
}

fn opt(s: &mut Out, e: Option<&Expr>) {
    match e {
        Some(e) => node(s, e),
        None => s.push_str("<>"),
    }
}

/// `outToken`: a string with read.c's special characters backslashed.
fn token(s: &mut Out, t: &str) {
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

/// `_outString`: a String node.
fn string_node(s: &mut Out, t: &str) {
    s.push('"');
    if !t.is_empty() {
        token(s, t);
    }
    s.push('"');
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
fn datum(s: &mut Out, c: &Const, d: &Datum) {
    let bytes: Vec<u8> = match d {
        Datum::ByVal(w) => byval_word(c.consttype, c.constlen, *w)
            .to_le_bytes()
            .to_vec(),
        p => match c.constlen {
            -1 => {
                let p = p.as_bytes();
                let mut v = ((p.len() as u32 + 4) << 2).to_le_bytes().to_vec();
                v.extend_from_slice(p);
                v
            }
            -2 => {
                let mut v = p.as_bytes().to_vec();
                v.push(0);
                v
            }
            _ => p.as_bytes().to_vec(),
        },
    };
    let len = match d {
        Datum::ByVal(_) => c.constlen as usize,
        _ => bytes.len(),
    };
    let _ = write!(s, "{len} [ ");
    for x in bytes {
        let _ = write!(s, "{} ", x as i8);
    }
    s.push(']');
}

fn case_when(s: &mut Out, w: &CaseWhen) {
    s.push_str("{CASEWHEN :expr ");
    node(s, &w.expr);
    s.push_str(" :result ");
    node(s, &w.result);
    s.push_str(" :location -1}");
}

/// `outNode` for an expression.
fn node(s: &mut Out, e: &Expr) {
    macro_rules! w {
        ($($arg:tt)*) => { let _ = write!(s, $($arg)*); };
    }
    match e {
        Expr::Var(v) => {
            w!(
                "{{VAR :varno {} :varattno {} :vartype {} :vartypmod {} :varcollid {} \
                 :varnullingrels (b",
                v.varno,
                v.varattno,
                v.vartype,
                v.vartypmod,
                v.varcollid
            );
            let mut n: Vec<usize> = s.nulling(v).to_vec();
            let l = s.levels.len().checked_sub(1 + v.varlevelsup as usize);
            if s.gnull
                .iter()
                .any(|(gl, g, cols)| l == Some(*gl) && v.varno == *g && cols.contains(&v.varattno))
            {
                n.push(v.varno);
            }
            for j in n {
                w!(" {j}");
            }
            w!(
                ") :varlevelsup {} :varreturningtype {} :varnosyn {} :varattnosyn {} :location -1}}",
                v.varlevelsup,
                v.varreturningtype as u8,
                if v.varsyn.0 > 0 { v.varsyn.0 } else { v.varno },
                if v.varsyn.0 > 0 {
                    v.varsyn.1
                } else {
                    v.varattno
                }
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
            s.push_str(" :location -1");
            if f.syn.0 > 0 {
                let _ = write!(s, " :joinsyn {} {} {}", f.syn.0, f.syn.1, f.syn.2);
            }
            s.push('}');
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
        Expr::Returning(r) => {
            w!(
                "{{RETURNINGEXPR :retlevelsup {} :retold {} :retexpr ",
                r.retlevelsup,
                b(r.retold)
            );
            node(s, &r.retexpr);
            s.push('}');
        }
        Expr::Collate(c) => {
            s.push_str("{COLLATEEXPR :arg ");
            node(s, &c.arg);
            w!(" :collOid {} :location -1}}", c.coll_oid);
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
        Expr::ConvertRowtype(c) => {
            s.push_str("{CONVERTROWTYPEEXPR :arg ");
            node(s, &c.arg);
            w!(
                " :resulttype {} :convertformat {} :location -1}}",
                c.resulttype,
                c.convertformat as i32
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
            s.push_str(" :location -1");
            if c.syn.0 > 0 {
                let _ = write!(s, " :joinsyn {} {} {}", c.syn.0, c.syn.1, c.syn.2);
            }
            s.push('}');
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
        Expr::Row(r) if let Some(v) = stored_whole_row(s, r) => node(s, &Expr::Var(v)),
        Expr::Row(r) => {
            s.push_str("{ROWEXPR :args ");
            list(s, &r.args, node);
            w!(
                " :row_typeid {} :row_format {} :colnames ",
                r.row_typeid,
                r.row_format as i32
            );
            strings(s, &r.colnames);
            s.push_str(" :location -1}");
        }
        Expr::FieldSelect(f) => {
            s.push_str("{FIELDSELECT :arg ");
            node(s, &f.arg);
            w!(
                " :fieldnum {} :resulttype {} :resulttypmod {} :resultcollid {}}}",
                f.fieldnum,
                f.resulttype,
                f.resulttypmod,
                f.resultcollid
            );
        }
        Expr::FieldStore(f) => {
            s.push_str("{FIELDSTORE :arg ");
            node(s, &f.arg);
            s.push_str(" :newvals ");
            list(s, &f.newvals, node);
            s.push_str(" :fieldnums ");
            oids(s, 'i', &f.fieldnums);
            w!(" :resulttype {}}}", f.resulttype);
        }
        Expr::RowCompare(r) => {
            w!("{{ROWCOMPARE :cmptype {} :opnos ", r.rctype);
            oids(s, 'o', &r.opnos);
            s.push_str(" :opfamilies ");
            oids(s, 'o', &r.opfamilies);
            s.push_str(" :inputcollids ");
            oids(s, 'o', &r.inputcollids);
            s.push_str(" :largs ");
            list(s, &r.largs, node);
            s.push_str(" :rargs ");
            list(s, &r.rargs, node);
            s.push('}');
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
        Expr::JsonValueExpr(j) => {
            s.push_str("{JSONVALUEEXPR :raw_expr ");
            node(s, &j.raw_expr);
            s.push_str(" :formatted_expr ");
            opt(s, j.formatted_expr.as_ref());
            s.push_str(" :format ");
            json_format(s, &j.format);
            s.push('}');
        }
        Expr::JsonConstructor(c) => {
            w!("{{JSONCONSTRUCTOREXPR :type {} :args ", c.ctype as i32);
            list(s, &c.args, node);
            s.push_str(" :func ");
            opt(s, c.func.as_ref());
            s.push_str(" :coercion ");
            opt(s, c.coercion.as_ref());
            s.push_str(" :returning {JSONRETURNING :format ");
            json_format(s, &c.returning.format);
            w!(
                " :typid {} :typmod {}}} :orig_query ",
                c.returning.typid,
                c.returning.typmod
            );
            match &c.orig_query {
                Some(q) => query(s, q, false),
                None => s.push_str("<>"),
            }
            s.push_str(" :format ");
            match &c.format {
                Some(f) => json_format(s, f),
                None => s.push_str("<>"),
            }
            w!(
                " :absent_on_null {} :unique {} :location -1}}",
                c.absent_on_null,
                c.unique
            );
        }
        Expr::JsonExpr(j) => {
            w!("{{JSONEXPR :op {} :column_name ", j.op as i32);
            match &j.column_name {
                Some(c) => token(s, c),
                None => s.push_str("<>"),
            }
            s.push_str(" :formatted_expr ");
            node(s, &j.formatted_expr);
            s.push_str(" :format ");
            json_format(s, &j.format);
            s.push_str(" :path_spec ");
            node(s, &j.path_spec);
            s.push_str(" :passing_names ");
            if j.passing_names.is_empty() {
                s.push_str("<>");
            } else {
                s.push('(');
                for (i, n) in j.passing_names.iter().enumerate() {
                    if i > 0 {
                        s.push(' ');
                    }
                    string_node(s, n);
                }
                s.push(')');
            }
            s.push_str(" :passing_values ");
            list(s, &j.passing_values, node);
            s.push_str(" :returning {JSONRETURNING :format ");
            json_format(s, &j.returning.format);
            w!(
                " :typid {} :typmod {}}} :on_empty ",
                j.returning.typid,
                j.returning.typmod
            );
            json_behavior(s, j.on_empty.as_ref());
            s.push_str(" :on_error ");
            json_behavior(s, j.on_error.as_ref());
            w!(
                " :use_io_coercion {} :use_json_coercion {} :wrapper {} :omit_quotes {} :collation {} :location -1}}",
                j.use_io_coercion,
                j.use_json_coercion,
                j.wrapper as i32,
                j.omit_quotes,
                j.collation
            );
        }
        Expr::JsonIsPredicate(p) => {
            s.push_str("{JSONISPREDICATE :expr ");
            node(s, &p.expr);
            w!(
                " :format <> :item_type {} :unique_keys {} :exprBaseType {} :location -1}}",
                p.item_type as i32,
                p.unique_keys,
                p.expr_base_type
            );
        }
        // outXmlExpr
        Expr::XmlExpr(x) => {
            w!("{{XMLEXPR :op {} :name ", x.op as i32);
            opt_token(s, x.name.as_deref());
            s.push_str(" :named_args ");
            list(s, x.named_args(), node);
            s.push_str(" :arg_names ");
            strings(s, &x.arg_names);
            s.push_str(" :args ");
            list(s, x.plain_args(), node);
            w!(
                " :xmloption {} :indent {} :type {} :typmod {} :location {}}}",
                x.xmloption as i32,
                b(x.indent),
                x.typ,
                x.typmod,
                x.location.0
            );
        }
        Expr::CurrentOf(c) => {
            let cvarno = match c.args.first() {
                Some(Expr::Var(v)) => v.varno,
                _ => 0,
            };
            w!(
                "{{CURRENTOFEXPR :cvarno {} :cursor_name {} :cursor_param {}}}",
                cvarno,
                c.cursor_name,
                c.cursor_param
            );
        }
        Expr::MergeSupportFunc(m) => {
            w!(
                "{{MERGESUPPORTFUNC :msftype {} :msfcollid {} :location {}}}",
                m.msftype,
                m.msfcollid,
                m.location.0
            );
        }
        // Rejected wherever an expression is stored (DEFAULT, CHECK).
        Expr::Aggref(a) => {
            w!(
                "{{AGGREF :aggfnoid {} :aggtype {} :aggcollid {} :inputcollid {} \
                 :aggtranstype 0 :aggargtypes ",
                a.aggfnoid,
                a.aggtype,
                a.aggcollid,
                a.inputcollid
            );
            oids(s, 'o', &a.aggargtypes);
            s.push_str(" :aggdirectargs ");
            list(s, &a.aggdirectargs, node);
            s.push_str(" :args ");
            list(s, &a.args, target_entry);
            s.push_str(" :aggorder ");
            list(s, &a.aggorder, sort_clause);
            s.push_str(" :aggdistinct ");
            list(s, &a.aggdistinct, sort_clause);
            s.push_str(" :aggfilter ");
            opt(s, a.aggfilter.as_ref());
            w!(
                " :aggstar {} :aggvariadic {} :aggkind {} :aggpresorted false :agglevelsup {} \
                 :aggsplit 0 :aggno -1 :aggtransno -1 :location -1}}",
                b(a.aggstar),
                b(a.aggvariadic),
                a.aggkind as char,
                a.agglevelsup
            );
        }
        Expr::GroupingFunc(g) => {
            s.push_str("{GROUPINGFUNC :args ");
            list(s, &g.args, node);
            s.push_str(" :refs ");
            oids(s, 'i', &g.refs);
            w!(" :cols <> :agglevelsup {} :location -1}}", g.agglevelsup);
        }
        Expr::WindowFunc(wf) => {
            w!(
                "{{WINDOWFUNC :winfnoid {} :wintype {} :wincollid {} :inputcollid {} :args ",
                wf.winfnoid,
                wf.wintype,
                wf.wincollid,
                wf.inputcollid
            );
            list(s, &wf.args, node);
            s.push_str(" :aggfilter ");
            opt(s, wf.aggfilter.as_ref());
            w!(
                " :runCondition <> :winref {} :winstar {} :winagg {} :ignore_nulls {} :location -1}}",
                wf.winref,
                b(wf.winstar),
                b(wf.winagg),
                wf.ignore_nulls
            );
        }
        Expr::SubLink(l) => {
            let t = match l.sub_link_type {
                SubLinkType::Exists => 0,
                SubLinkType::All => 1,
                SubLinkType::Any => 2,
                SubLinkType::RowCompare => 3,
                SubLinkType::Expr => 4,
                SubLinkType::MultiExpr => 5,
                SubLinkType::Array => 6,
            };
            w!(
                "{{SUBLINK :subLinkType {t} :subLinkId {} :testexpr ",
                l.sub_link_id
            );
            opt(s, l.testexpr.as_ref());
            s.push_str(" :operName ");
            match (&l.testexpr, l.sub_link_type) {
                (Some(e), SubLinkType::Any | SubLinkType::All | SubLinkType::RowCompare) => {
                    let opno = match e {
                        Expr::Op(o) => Some(o.opno),
                        Expr::Bool(b) => b.args.first().and_then(|a| match a {
                            Expr::Op(o) => Some(o.opno),
                            _ => None,
                        }),
                        _ => None,
                    };
                    let name = (opno.zip(s.cat))
                        .and_then(|(o, c)| c.oper(o).map(|o| o.oprname.clone()))
                        .unwrap_or_default();
                    s.push_str("(\"");
                    s.push_str(&name);
                    s.push_str("\")");
                }
                _ => s.push_str("<>"),
            }
            s.push_str(" :subselect ");
            query(s, &l.subselect, false);
            s.push_str(" :location -1}");
        }
        Expr::SubPlan(_) => unreachable!("subplans are not stored"),
    }
}

/// `{PARAM ...}`.
fn param(s: &mut Out, p: &Param) {
    let kind = match p.paramkind {
        ParamKind::Extern => 0,
        ParamKind::Exec => 1,
        ParamKind::Sublink => 2,
        ParamKind::MultiExpr => 3,
    };
    let _ = write!(
        s,
        "{{PARAM :paramkind {kind} :paramid {} :paramtype {} :paramtypmod {} :paramcollid {} \
         :location -1}}",
        p.paramid, p.paramtype, p.paramtypmod, p.paramcollid
    );
}

fn target_entry(s: &mut Out, t: &TargetEntry) {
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
fn cols(s: &mut Out, attnos: &[i16]) {
    s.push_str("(b");
    for a in attnos {
        let _ = write!(s, " {}", *a as i32 + 7);
    }
    s.push(')');
}

fn alias(s: &mut Out, a: &Alias) {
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
            string_node(s, c);
        }
        s.push(')');
    }
    s.push('}');
}

/// An integer or OID list (`(i 1 2)`, `(o 25)`), `<>` if empty.
fn json_table_plan(s: &mut Out, p: &JsonTablePlan) {
    match p {
        JsonTablePlan::PathScan(c) => {
            s.push_str("{JSONTABLEPATHSCAN :path {JSONTABLEPATH :value ");
            node(s, &Expr::Const(c.path.clone()));
            s.push_str(" :name ");
            token(s, &c.name);
            let _ = write!(s, "}} :errorOnError {} :child ", c.error_on_error);
            match &c.child {
                Some(ch) => json_table_plan(s, ch),
                None => s.push_str("<>"),
            }
            let _ = write!(s, " :colMin {} :colMax {}}}", c.col_min, c.col_max);
        }
        JsonTablePlan::SiblingJoin(l, r) => {
            s.push_str("{JSONTABLESIBLINGJOIN :lplan ");
            json_table_plan(s, l);
            s.push_str(" :rplan ");
            json_table_plan(s, r);
            s.push('}');
        }
    }
}

/// `_outTableFunc`.
fn table_func(s: &mut Out, tf: &TableFunc) {
    use std::fmt::Write;
    let xml = match &tf.plan {
        TableFuncPlan::Xml(x) => Some(&**x),
        TableFuncPlan::Json(_) => None,
    };
    s.push_str(if xml.is_some() {
        "{TABLEFUNC :functype 0 :ns_uris "
    } else {
        "{TABLEFUNC :functype 1 :ns_uris "
    });
    match xml {
        Some(x) => {
            list(s, &x.ns_uris, node);
            s.push_str(" :ns_names ");
            list(s, &x.ns_names, |s, n| match n {
                Some(n) => string_node(s, n),
                None => s.push_str("<>"),
            });
        }
        None => s.push_str("<> :ns_names <>"),
    }
    s.push_str(" :docexpr ");
    node(s, &tf.docexpr);
    s.push_str(" :rowexpr ");
    opt(s, xml.map(|x| &x.rowexpr));
    s.push_str(" :colnames ");
    list(s, &tf.colnames, |s, n| string_node(s, n));
    s.push_str(" :coltypes ");
    oids(s, 'o', &tf.coltypes);
    s.push_str(" :coltypmods ");
    oids(s, 'i', &tf.coltypmods);
    s.push_str(" :colcollations ");
    oids(s, 'o', &tf.colcollations);
    s.push_str(" :colexprs ");
    match xml {
        Some(x) => {
            list(s, &x.colexprs, |s, e| opt(s, e.as_ref()));
            s.push_str(" :coldefexprs ");
            list(s, &x.coldefexprs, |s, e| opt(s, e.as_ref()));
        }
        None => s.push_str("<> :coldefexprs <>"),
    }
    s.push_str(" :colvalexprs ");
    list(s, &tf.colvalexprs, |s, e| opt(s, e.as_ref()));
    s.push_str(" :passingvalexprs ");
    match &tf.docexpr {
        Expr::JsonExpr(j) => list(s, &j.passing_values, node),
        _ => s.push_str("<>"),
    }
    s.push_str(" :notnulls (b");
    if let Some(x) = xml {
        for (i, _) in x.notnulls.iter().enumerate().filter(|(_, n)| **n) {
            let _ = write!(s, " {i}");
        }
    }
    s.push_str(") :plan ");
    match &tf.plan {
        TableFuncPlan::Json(p) => json_table_plan(s, p),
        TableFuncPlan::Xml(_) => s.push_str("<>"),
    }
    let _ = write!(
        s,
        " :ordinalitycol {} :location -1}}",
        xml.map_or(-1, |x| x.ordinalitycol)
    );
}

fn oids<T: std::fmt::Display>(s: &mut Out, tag: char, l: &[T]) {
    if l.is_empty() {
        s.push_str("<>");
        return;
    }
    let _ = write!(s, "({tag}");
    for v in l {
        let _ = write!(s, " {v}");
    }
    s.push(')');
}

fn opt_token(s: &mut Out, t: Option<&str>) {
    match t {
        Some(t) => token(s, t),
        None => s.push_str("<>"),
    }
}

fn sort_clause(s: &mut Out, c: &SortGroupClause) {
    // A `>` operator sorts in reverse (btree strategy 5).
    let (reverse, hashable) = match s.cat {
        Some(cat) => (
            cat.amops_of(c.sortop)
                .any(|a| a.amopmethod == 403 && a.amopstrategy == 5),
            cat.oper(c.eqop).is_some_and(|o| o.oprcanhash),
        ),
        None => (false, false),
    };
    let _ = write!(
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

fn window_clause(s: &mut Out, w: &WindowClause) {
    s.push_str("{WINDOWCLAUSE :name ");
    opt_token(s, w.name.as_deref());
    s.push_str(" :refname ");
    opt_token(s, w.refname.as_deref());
    s.push_str(" :partitionClause ");
    list(s, &w.partition_clause, sort_clause);
    s.push_str(" :orderClause ");
    list(s, &w.order_clause, sort_clause);
    let _ = write!(s, " :frameOptions {} :startOffset ", w.frame_options);
    opt(s, w.start_offset.as_ref());
    s.push_str(" :endOffset ");
    opt(s, w.end_offset.as_ref());
    let _ = write!(
        s,
        " :startInRangeFunc {} :endInRangeFunc {} :inRangeColl {} :inRangeAsc {} \
         :inRangeNullsFirst {} :winref {} :copiedOrder {}}}",
        w.start_in_range_func,
        w.end_in_range_func,
        w.in_range_coll,
        b(w.in_range_asc),
        b(w.in_range_nulls_first),
        w.winref,
        b(w.copied_order)
    );
}

fn cte(s: &mut Out, c: &CommonTableExpr) {
    s.push_str("{COMMONTABLEEXPR :ctename ");
    token(s, &c.ctename);
    let m = match c.materialized {
        CteMaterialize::Default => 0,
        CteMaterialize::Always => 1,
        CteMaterialize::Never => 2,
    };
    s.push_str(" :aliascolnames ");
    strings(s, &c.aliascolnames);
    let _ = write!(s, " :ctematerialized {m} :ctequery ");
    // A WITH query sees none of this level's relations.
    let saved = s.levels.last_mut().map(std::mem::take);
    query(s, &c.query, false);
    if let (Some(l), Some(v)) = (s.levels.last_mut(), saved) {
        *l = v;
    }
    s.push_str(" :search_clause ");
    match &c.search_clause {
        None => s.push_str("<>"),
        Some(sc) => {
            s.push_str("{CTESEARCHCLAUSE :search_col_list ");
            strings(s, &sc.col_list);
            let _ = write!(
                s,
                " :search_breadth_first {} :search_seq_column ",
                b(sc.breadth_first)
            );
            token(s, &sc.seq_column);
            let _ = write!(s, " :location {}}}", sc.location.0);
        }
    }
    s.push_str(" :cycle_clause ");
    match &c.cycle_clause {
        None => s.push_str("<>"),
        Some(cc) => {
            s.push_str("{CTECYCLECLAUSE :cycle_col_list ");
            strings(s, &cc.col_list);
            s.push_str(" :cycle_mark_column ");
            token(s, &cc.mark_column);
            s.push_str(" :cycle_mark_value ");
            node(s, &cc.mark_value);
            s.push_str(" :cycle_mark_default ");
            node(s, &cc.mark_default);
            s.push_str(" :cycle_path_column ");
            token(s, &cc.path_column);
            let _ = write!(
                s,
                " :location {} :cycle_mark_type {} :cycle_mark_typmod {} :cycle_mark_collation {} \
                 :cycle_mark_neop {}}}",
                cc.location.0, cc.mark_type, cc.mark_typmod, cc.mark_collation, cc.mark_neop
            );
        }
    }
    let _ = write!(
        s,
        " :location -1 :cterecursive {} :cterefcount {} :ctecolnames ",
        b(c.recursive),
        c.refcount
    );
    strings(s, &c.colnames);
    s.push_str(" :ctecoltypes ");
    oids(s, 'o', &c.coltypes);
    s.push_str(" :ctecoltypmods ");
    oids(s, 'i', &c.coltypmods);
    s.push_str(" :ctecolcollations ");
    oids(s, 'o', &c.colcollations);
    s.push('}');
}

/// A list of String nodes.
fn strings(s: &mut Out, l: &[String]) {
    if l.is_empty() {
        s.push_str("<>");
        return;
    }
    s.push('(');
    for (i, c) in l.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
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

fn set_op(s: &mut Out, c: &SetOpChild) {
    match c {
        SetOpChild::Leaf(r) => {
            let _ = write!(s, "{{RANGETBLREF :rtindex {r}}}");
        }
        SetOpChild::Op(op) => {
            let k = match op.op {
                SetOpKind::Union => 1,
                SetOpKind::Intersect => 2,
                SetOpKind::Except => 3,
            };
            let _ = write!(s, "{{SETOPERATIONSTMT :op {k} :all {} :larg ", b(op.all));
            set_op(s, &op.larg);
            s.push_str(" :rarg ");
            set_op(s, &op.rarg);
            s.push_str(" :colTypes ");
            oids(s, 'o', &op.col_types);
            s.push_str(" :colTypmods ");
            oids(s, 'i', &op.col_typmods);
            s.push_str(" :colCollations ");
            oids(s, 'o', &op.col_collations);
            s.push_str(" :groupClauses ");
            list(s, &op.group_clauses, sort_clause);
            s.push('}');
        }
    }
}

/// Per range table entry, the outer joins that null its columns.
type Nulling = Vec<Vec<usize>>;

/// The nulling of the relations under `n` as seen above it; `at` gets,
/// per join, the nulling inside its ON clause and at its output.
fn nulling(n: &JoinNode, q: &Query, at: &mut Vec<Option<(Nulling, Nulling)>>) -> Nulling {
    let size = q.rtable.len() + 2;
    match n {
        JoinNode::Rel(_) => vec![Vec::new(); size],
        JoinNode::Join(j) => {
            let l = nulling(&j.larg, q, at);
            let r = nulling(&j.rarg, q, at);
            let (lr, rr) = (rels_under(&j.larg), rels_under(&j.rarg));
            let mut inside = vec![Vec::new(); size];
            for (i, v) in inside.iter_mut().enumerate() {
                v.extend(&l[i]);
                v.extend(&r[i]);
            }
            let mut out = inside.clone();
            let null_left = matches!(j.jointype, JoinType::Right | JoinType::Full);
            let null_right = matches!(j.jointype, JoinType::Left | JoinType::Full);
            for (rels, null) in [(&lr, null_left), (&rr, null_right)] {
                if null {
                    for &r in rels {
                        out[r].push(j.rtindex);
                        out[r].sort_unstable();
                    }
                }
            }
            if let Some(slot) = at.get_mut(j.rtindex) {
                *slot = Some((inside, out.clone()));
            }
            out
        }
    }
}

/// The range table entries a join tree node covers (joins included).
fn rels_under(n: &JoinNode) -> Vec<usize> {
    match n {
        JoinNode::Rel(r) => vec![*r],
        JoinNode::Join(j) => {
            let mut v = rels_under(&j.larg);
            v.extend(rels_under(&j.rarg));
            v.push(j.rtindex);
            v
        }
    }
}

fn join_node(s: &mut Out, n: &JoinNode, q: &Query, at: &[Option<(Nulling, Nulling)>]) {
    match n {
        JoinNode::Rel(r) => {
            let _ = write!(s, "{{RANGETBLREF :rtindex {r}}}");
        }
        JoinNode::Join(j) => {
            let jt = match j.jointype {
                JoinType::Inner => 0,
                JoinType::Left => 1,
                JoinType::Full => 2,
                JoinType::Right => 3,
                JoinType::Semi => 4,
                JoinType::Anti => 5,
                JoinType::RightSemi => 6,
                JoinType::RightAnti => 7,
                JoinType::UniqueOuter | JoinType::UniqueInner | JoinType::UniqueInnerPartial => 0,
            };
            let _ = write!(
                s,
                "{{JOINEXPR :jointype {jt} :isNatural {} :larg ",
                b(j.info.natural)
            );
            join_node(s, &j.larg, q, at);
            s.push_str(" :rarg ");
            join_node(s, &j.rarg, q, at);
            s.push_str(" :usingClause ");
            strings(s, &j.info.using);
            s.push_str(" :join_using_alias ");
            match &j.info.using_alias {
                Some(a) => alias(s, a),
                None => s.push_str("<>"),
            }
            s.push_str(" :quals ");
            let inside = at
                .get(j.rtindex)
                .and_then(|a| a.as_ref())
                .map(|a| a.0.clone());
            let saved = std::mem::replace(s.levels.last_mut().unwrap(), inside.unwrap_or_default());
            opt(s, j.quals.as_ref());
            *s.levels.last_mut().unwrap() = saved;
            s.push_str(" :alias ");
            match q.rtable.get(j.rtindex - 1).and_then(|r| r.alias.as_ref()) {
                Some(a) => alias(s, a),
                None => s.push_str("<>"),
            }
            let _ = write!(s, " :rtindex {}}}", j.rtindex);
        }
    }
}

/// `outNode` of a Query.
fn query(s: &mut Out, q: &Query, is_return: bool) {
    macro_rules! w {
        ($($arg:tt)*) => { let _ = write!(s, $($arg)*); };
    }
    let grti = q.group_rte().map_or(0, |g| g.0);

    let mut srfs = false;
    let group_exprs = q.group_rte().map_or(&[][..], |g| g.1);
    for e in q.target_list.iter().map(|t| &t.expr).chain(group_exprs) {
        walk_expr(e, 0, &mut |e, _| {
            srfs |= matches!(e, Expr::Func(f) if f.funcretset);
            true
        });
    }
    let sublinks = q.exprs().iter().any(|e| {
        let mut f = false;
        walk_expr(e, 0, &mut |e, d| {
            f |= d == 0 && matches!(e, Expr::SubLink(_));
            d == 0
        });
        f
    });
    let utility = q.utility.as_ref().map(|n| {
        let mut o = Out::default();
        o.push_str("{NOTIFYSTMT :conditionname ");
        token(&mut o, &n.conditionname);
        o.push_str(" :payload ");
        match &n.payload {
            Some(p) => token(&mut o, p),
            None => o.push_str("<>"),
        }
        o.push('}');
        o.s
    });
    let cmd = match q.command_type {
        _ if utility.is_some() => 6,
        CmdType::Select => 1,
        CmdType::Update => 2,
        CmdType::Insert => 3,
        CmdType::Delete => 4,
        CmdType::Merge => 5,
    };
    w!(
        "{{QUERY :commandType {cmd} :querySource 0 :canSetTag true :utilityStmt {} \
         :resultRelation {} :hasAggs {} :hasWindowFuncs {} :hasTargetSRFs {} \
         :hasSubLinks {} :hasDistinctOn {} :hasRecursive {} :hasModifyingCTE false \
         :hasForUpdate {} :hasRowSecurity false :hasGroupRTE {} :isReturn {} :cteList ",
        utility.as_deref().unwrap_or("<>"),
        q.result_relation,
        b(q.has_aggs),
        b(q.has_window_funcs),
        b(srfs),
        b(sublinks),
        b(q.has_distinct_on),
        b(q.cte_list.iter().any(|c| c.recursive)),
        b(!q.row_marks.is_empty()),
        b(grti > 0),
        b(is_return || q.is_return)
    );
    // Nulling at the top (target list, WHERE) and inside each join.
    let mut at = vec![None; q.rtable.len() + 2];
    let mut top: Nulling = vec![Vec::new(); q.rtable.len() + 2];
    for n in &q.jointree.fromlist {
        let m = nulling(n, q, &mut at);
        for (t, v) in top.iter_mut().zip(m) {
            t.extend(v);
        }
    }
    s.levels.push(Vec::new());
    list(s, &q.cte_list, cte);

    // The columns each relation entry reads (markVarForSelectPriv).
    let mut selected: Vec<Vec<i16>> = vec![Vec::new(); q.rtable.len() + 1];
    let mut mark = |e: &Expr, depth: u32| {
        if let Expr::Var(v) = e
            && v.varlevelsup == depth
            && let Some(c) = selected.get_mut(v.varno)
        {
            c.push(v.varattno);
        }
        true
    };
    walk_query(q, 0, &mut mark);
    for (rti, a) in std::mem::take(&mut s.extra_selected) {
        if let Some(c) = selected.get_mut(rti) {
            c.push(a);
        }
    }
    let write = matches!(
        q.command_type,
        CmdType::Insert | CmdType::Update | CmdType::Delete
    );
    let leaves: Vec<usize> = match &q.set_operations {
        Some(op) => {
            fn walk(c: &SetOpChild, out: &mut Vec<usize>) {
                match c {
                    SetOpChild::Leaf(r) => out.push(*r),
                    SetOpChild::Op(o) => {
                        walk(&o.larg, out);
                        walk(&o.rarg, out);
                    }
                }
            }
            let mut v = Vec::new();
            walk(&SetOpChild::Op(op.clone()), &mut v);
            v
        }
        None => Vec::new(),
    };
    s.push_str(" :rtable ");
    let mut perms = Vec::new();
    if q.rtable.is_empty() {
        s.push_str("<>");
    } else {
        s.push('(');
        for (i, rte) in q.rtable.iter().enumerate() {
            let rti = i + 1;
            if i > 0 {
                s.push(' ');
            }
            s.push_str("{RANGETBLENTRY :alias ");
            match &rte.alias {
                Some(a) => alias(s, a),
                None => s.push_str("<>"),
            }
            s.push_str(" :eref ");
            alias(s, &rte.eref);
            let target = write && rti == q.result_relation;
            let in_from = !target
                && !leaves.contains(&rti)
                && !matches!(rte.kind, RteKind::Group { .. })
                && !(s.rule && rule_placeholder(q, rti))
                && !(q.command_type == CmdType::Insert && matches!(rte.kind, RteKind::Subquery(_)));
            match &rte.kind {
                RteKind::Relation {
                    relid,
                    relkind,
                    inh,
                } => {
                    perms.push((rti, *relid, *inh));
                    w!(
                        " :rtekind 0 :relid {relid} :inh {} :relkind {} :rellockmode {} \
                         :perminfoindex {} :tablesample ",
                        b(*inh),
                        *relkind as char,
                        if target { 3 } else { 1 },
                        perms.len()
                    );
                    match &rte.tablesample {
                        Some(ts) => {
                            *s.levels.last_mut().unwrap() = Vec::new();
                            w!("{{TABLESAMPLECLAUSE :tsmhandler {} :args ", ts.tsmhandler);
                            list(s, &ts.args, node);
                            s.push_str(" :repeatable ");
                            opt(s, ts.repeatable.as_ref());
                            s.push('}');
                        }
                        None => s.push_str("<>"),
                    }
                }
                RteKind::Subquery(sq) => {
                    s.push_str(" :rtekind 1 :subquery ");
                    *s.levels.last_mut().unwrap() = Vec::new();
                    query(s, sq, false);
                    s.push_str(if rte.security_barrier {
                        " :security_barrier true"
                    } else {
                        " :security_barrier false"
                    });
                    s.push_str(" :relid 0 :inh false :relkind <> :rellockmode 0 :perminfoindex 0");
                }
                RteKind::Join {
                    jointype,
                    aliasvars,
                } => {
                    let jt = match jointype {
                        JoinType::Inner => 0,
                        JoinType::Left => 1,
                        JoinType::Full => 2,
                        JoinType::Right => 3,
                        JoinType::Semi => 4,
                        JoinType::Anti => 5,
                        JoinType::RightSemi => 6,
                        JoinType::RightAnti => 7,
                        JoinType::UniqueOuter
                        | JoinType::UniqueInner
                        | JoinType::UniqueInnerPartial => 0,
                    };
                    // The join's inputs: its join tree node's children.
                    fn find(n: &JoinNode, rti: usize) -> Option<&JoinTree> {
                        match n {
                            JoinNode::Rel(_) => None,
                            JoinNode::Join(j) if j.rtindex == rti => Some(j),
                            JoinNode::Join(j) => find(&j.larg, rti).or_else(|| find(&j.rarg, rti)),
                        }
                    }
                    let width = |n: &JoinNode| {
                        let r = match n {
                            JoinNode::Rel(r) => *r,
                            JoinNode::Join(j) => j.rtindex,
                        };
                        let names = q.rtable.get(r - 1).map(|r| &r.eref.colnames);
                        names.map_or(0, |c| c.iter().filter(|n| !n.is_empty()).count())
                    };
                    let j = q.jointree.fromlist.iter().find_map(|n| find(n, rti));
                    let (nl, nr) = j.map_or((0, 0), |j| (width(&j.larg), width(&j.rarg)));
                    let merged = j.map_or_else(
                        || (nl + nr).saturating_sub(aliasvars.len()),
                        |j| j.info.mergedcols,
                    );
                    w!(" :rtekind 2 :jointype {jt} :joinmergedcols {merged} :joinaliasvars ");
                    let out = at.get(rti).and_then(|a| a.as_ref()).map(|a| a.1.clone());
                    *s.levels.last_mut().unwrap() = out.unwrap_or_default();
                    list(s, aliasvars, node);
                    let (lc, rc) = match j {
                        Some(j) if !j.info.leftcols.is_empty() || !j.info.rightcols.is_empty() => {
                            (j.info.leftcols.clone(), j.info.rightcols.clone())
                        }
                        _ => ((1..=nl).collect(), (1..=nr).collect()),
                    };
                    s.push_str(" :joinleftcols ");
                    oids(s, 'i', &lc);
                    s.push_str(" :joinrightcols ");
                    oids(s, 'i', &rc);
                    s.push_str(" :join_using_alias ");
                    match j.and_then(|j| j.info.using_alias.as_ref()) {
                        Some(a) => alias(s, a),
                        None => s.push_str("<>"),
                    }
                }
                RteKind::Function {
                    functions,
                    ordinality,
                } => {
                    s.push_str(" :rtekind 3 :functions ");
                    *s.levels.last_mut().unwrap() = Vec::new();
                    list(s, functions, |s, f| {
                        s.push_str("{RANGETBLFUNCTION :funcexpr ");
                        node(s, &f.funcexpr);
                        let _ = write!(s, " :funccolcount {} :funccolnames ", f.colcount);
                        if f.coldefs.is_empty() {
                            s.push_str("<>");
                        } else {
                            s.push('(');
                            for (i, c) in f.coldefs.iter().enumerate() {
                                if i > 0 {
                                    s.push(' ');
                                }
                                string_node(s, &c.0);
                            }
                            s.push(')');
                        }
                        let types: Vec<Oid> = f.coldefs.iter().map(|c| c.1).collect();
                        let mods: Vec<i32> = f.coldefs.iter().map(|c| c.2).collect();
                        let colls = vec![0 as Oid; types.len()];
                        s.push_str(" :funccoltypes ");
                        oids(s, 'o', &types);
                        s.push_str(" :funccoltypmods ");
                        oids(s, 'i', &mods);
                        s.push_str(" :funccolcollations ");
                        oids(s, 'o', &colls);
                        s.push_str(" :funcparams (b)}");
                    });
                    w!(" :funcordinality {}", b(*ordinality));
                }
                RteKind::TableFunc(tf) => {
                    s.push_str(" :rtekind 4 :tablefunc ");
                    *s.levels.last_mut().unwrap() = Vec::new();
                    table_func(s, tf);
                }
                RteKind::Values {
                    lists,
                    coltypes,
                    coltypmods,
                } => {
                    s.push_str(" :rtekind 5 :values_lists ");
                    *s.levels.last_mut().unwrap() = Vec::new();
                    list(s, lists, |s, l| list(s, l, node));
                    s.push_str(" :coltypes ");
                    oids(s, 'o', coltypes);
                    s.push_str(" :coltypmods ");
                    oids(s, 'i', coltypmods);
                    let colls: Vec<Oid> = (0..coltypes.len())
                        .map(|c| {
                            lists
                                .first()
                                .and_then(|l| l.get(c))
                                .map_or(0, Expr::collation)
                        })
                        .collect();
                    s.push_str(" :colcollations ");
                    oids(s, 'o', &colls);
                }
                RteKind::Enr { .. } => {
                    // (never stored: a transition table lives for one call)
                    s.push_str(" :rtekind 7");
                }
                RteKind::Group { exprs } => {
                    s.push_str(" :rtekind 9 :groupexprs ");
                    *s.levels.last_mut().unwrap() = top.clone();
                    list(s, exprs, node);
                }
                RteKind::Cte {
                    ctename,
                    levelsup,
                    self_reference,
                } => {
                    s.push_str(" :rtekind 6 :ctename ");
                    token(s, ctename);
                    w!(
                        " :ctelevelsup {levelsup} :self_reference {}",
                        b(*self_reference)
                    );
                    let c = (*levelsup == 0)
                        .then(|| q.cte_list.iter().find(|c| &c.ctename == ctename))
                        .flatten();
                    let (t, m, co) = c.map_or((&[][..], &[][..], &[][..]), |c| {
                        (&c.coltypes[..], &c.coltypmods[..], &c.colcollations[..])
                    });
                    s.push_str(" :coltypes ");
                    oids(s, 'o', t);
                    s.push_str(" :coltypmods ");
                    oids(s, 'i', m);
                    s.push_str(" :colcollations ");
                    oids(s, 'o', co);
                }
            }
            // (a VALUES list reading other entries is LATERAL: a rule's)
            let lateral = match &rte.kind {
                RteKind::TableFunc(tf) => tf.lateral,
                RteKind::Subquery(_) | RteKind::Function { .. } => q.lateral.contains(&rti),
                RteKind::Values { lists, .. } => {
                    (lists.iter().flatten()).any(|e| e.vars().iter().any(|v| v.varlevelsup == 0))
                }
                _ => false,
            };
            w!(
                " :lateral {} :inFromCl {} :securityQuals <>}}",
                b(lateral),
                b(in_from)
            );
        }
        s.push(')');
    }
    s.push_str(" :rteperminfos ");
    if perms.is_empty() {
        s.push_str("<>");
    } else {
        s.push('(');
        for (i, (rti, relid, inh)) in perms.iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            let c = &mut selected[*rti];
            c.sort_unstable();
            c.dedup();
            let target = write && *rti == q.result_relation;
            // ACL_INSERT 1, ACL_SELECT 2, ACL_UPDATE 4, ACL_DELETE 8.
            let required = if target {
                let w = match q.command_type {
                    CmdType::Insert => 1,
                    CmdType::Update => 4,
                    _ => 8,
                };
                w | if c.is_empty() { 0 } else { 2 }
            } else {
                2
            };
            w!(
                "{{RTEPERMISSIONINFO :relid {relid} :inh {} :requiredPerms {required} \
                 :checkAsUser 0 :selectedCols ",
                b(*inh)
            );
            cols(s, c);
            let set: Vec<i16> = if target {
                (q.target_list.iter())
                    .filter(|t| !t.resjunk)
                    .map(|t| t.resno)
                    .collect()
            } else {
                Vec::new()
            };
            let (ins, upd) = match q.command_type {
                CmdType::Insert => (set, Vec::new()),
                CmdType::Update => (Vec::new(), set),
                _ => (Vec::new(), Vec::new()),
            };
            s.push_str(" :insertedCols ");
            cols(s, &ins);
            s.push_str(" :updatedCols ");
            cols(s, &upd);
            s.push('}');
        }
        s.push(')');
    }
    *s.levels.last_mut().unwrap() = top.clone();
    if utility.is_some() {
        // (a utility query has no jointree)
        s.push_str(" :jointree <> :mergeActionList ");
    } else {
        s.push_str(" :jointree {FROMEXPR :fromlist ");
        list(s, &q.jointree.fromlist, |s, n| join_node(s, n, q, &at));
        s.push_str(" :quals ");
        opt(s, q.jointree.quals.as_ref());
        s.push_str("} :mergeActionList ");
    }
    list(s, &q.merge_action_list, |s, a| {
        let kind = match a.match_kind {
            parser::ast::MergeMatchKind::Matched => 0,
            parser::ast::MergeMatchKind::NotMatchedBySource => 1,
            parser::ast::MergeMatchKind::NotMatchedByTarget => 2,
        };
        let cmd = match a.command {
            parser::ast::CmdType::Update => 2,
            parser::ast::CmdType::Insert => 3,
            parser::ast::CmdType::Delete => 4,
            _ => 7,
        };
        let _ = write!(
            s,
            "{{MERGEACTION :matchKind {kind} :commandType {cmd} :override {} :qual ",
            a.override_ as u8
        );
        opt(s, a.qual.as_ref());
        s.push_str(" :targetList ");
        list(s, &a.target_list, target_entry);
        s.push_str(" :updateColnos <>}");
    });
    let _ = write!(
        s,
        " :mergeTargetRelation {} :mergeJoinCondition ",
        q.merge_target_relation
    );
    opt(s, q.merge_join_condition.as_ref());
    s.push_str(" :targetList ");
    let sets = crate::analyze::expand_grouping_sets(&q.grouping_sets, q.group_distinct, None)
        .unwrap_or_default();
    let nulled: Vec<i16> = (q.group_clause.iter().enumerate())
        .filter(|(_, g)| sets.iter().any(|s| !s.contains(&g.tle_sort_group_ref)))
        .map(|(i, _)| i as i16 + 1)
        .collect();
    let pushed = !nulled.is_empty();
    if pushed {
        let l = s.levels.len() - 1;
        s.gnull.push((l, grti, nulled));
    }
    list(s, &q.target_list, target_entry);
    if q.returning_list.is_empty() {
        s.push_str(" :override 0 :onConflict ");
        on_conflict(s, q);
        s.push_str(" :returningOldAlias <> :returningNewAlias <> :returningList <>");
    } else {
        s.push_str(" :override 0 :onConflict ");
        on_conflict(s, q);
        for (f, a) in [
            (" :returningOldAlias ", &q.returning_old_alias),
            (" :returningNewAlias ", &q.returning_new_alias),
        ] {
            s.push_str(f);
            match a {
                Some(a) => token(s, a),
                None => s.push_str("<>"),
            }
        }
        s.push_str(" :returningList ");
        list(s, &q.returning_list, target_entry);
    }
    s.push_str(" :groupClause ");
    list(s, &q.group_clause, sort_clause);
    w!(" :groupDistinct {} :groupingSets ", b(q.group_distinct));
    list(s, &q.grouping_sets, grouping_set);
    s.push_str(" :havingQual ");
    opt(s, q.having_qual.as_ref());
    if pushed {
        s.gnull.pop();
    }
    s.push_str(" :windowClause ");
    list(s, &q.window_clause, window_clause);
    s.push_str(" :distinctClause ");
    list(s, &q.distinct_clause, sort_clause);
    s.push_str(" :sortClause ");
    list(s, &q.sort_clause, sort_clause);
    s.push_str(" :limitOffset ");
    opt(s, q.limit_offset.as_ref());
    s.push_str(" :limitCount ");
    opt(s, q.limit_count.as_ref());
    s.push_str(if q.limit_with_ties {
        " :limitOption 2 :rowMarks "
    } else {
        " :limitOption 0 :rowMarks "
    });
    list(s, &q.row_marks, |s, m| {
        use parser::ast::{LockClauseStrength as S, LockWaitPolicy as W};
        let strength = match m.strength {
            S::None => 0,
            S::ForKeyShare => 1,
            S::ForShare => 2,
            S::ForNoKeyUpdate => 3,
            S::ForUpdate => 4,
        };
        let wait = match m.wait {
            W::Block => 0,
            W::Skip => 1,
            W::Error => 2,
        };
        let _ = write!(
            s,
            "{{ROWMARKCLAUSE :rti {} :strength {strength} :waitPolicy {wait} :pushedDown false}}",
            m.rti
        );
    });
    s.push_str(" :setOperations ");
    match &q.set_operations {
        Some(op) => set_op(s, &SetOpChild::Op(op.clone())),
        None => s.push_str("<>"),
    }
    s.push_str(" :constraintDeps <> :withCheckOptions <> :stmt_location -1 :stmt_len -1}");
    s.levels.pop();
}

/// `outGroupingSet`.
/// `_outOnConflictExpr`. SET's entries are named after the target's
/// columns.
// ponytail: exclRelTlist is written empty (nothing reads it back).
fn on_conflict(s: &mut Out, q: &Query) {
    let Some(oc) = &q.on_conflict else {
        s.push_str("<>");
        return;
    };
    let action = match oc.action {
        OnConflictKind::Nothing => 1,
        OnConflictKind::Update => 2,
        OnConflictKind::Select => 3,
    };
    let _ = write!(s, "{{ONCONFLICTEXPR :action {action} :arbiterElems ");
    list(s, &oc.arbiter_elems, |s, e| {
        s.push_str("{INFERENCEELEM :expr ");
        node(s, &e.expr);
        let _ = write!(
            s,
            " :infercollid {} :inferopclass {}}}",
            e.infercollid, e.inferopclass
        );
    });
    s.push_str(" :arbiterWhere ");
    opt(s, oc.arbiter_where.as_ref());
    let _ = write!(
        s,
        " :constraint {} :lockStrength {} :onConflictSet ",
        oc.constraint, oc.lock_strength
    );
    let names = &q.rte(q.result_relation).eref.colnames;
    list(s, &oc.set, |s, (attnum, e)| {
        target_entry(
            s,
            &TargetEntry {
                expr: e.clone(),
                resno: *attnum,
                resname: names.get(*attnum as usize - 1).cloned(),
                ressortgroupref: 0,
                resorigtbl: 0,
                resorigcol: 0,
                resjunk: false,
            },
        )
    });
    s.push_str(" :onConflictWhere ");
    opt(s, oc.where_clause.as_ref());
    let _ = write!(s, " :exclRelIndex {} :exclRelTlist <>}}", oc.excl_rel_index);
}

fn grouping_set(s: &mut Out, g: &GroupingSet) {
    use parser::ast::GroupingSetKind as K;
    let kind = match g.kind {
        K::Empty => 0,
        K::Simple => 1,
        K::Rollup => 2,
        K::Cube => 3,
        K::Sets => 4,
    };
    let _ = write!(s, "{{GROUPINGSET :kind {kind} :content ");
    if g.kind == K::Simple {
        oids(s, 'i', &g.refs);
    } else {
        list(s, &g.content, grouping_set);
    }
    s.push_str(" :location -1}");
}

/// The whole-row Var of a table the analyzer expanded into `r`
/// (`makeWholeRowVar`), when writing view/rule queries and `r` still is
/// just that row.
fn stored_whole_row(s: &Out, r: &RowExpr) -> Option<Var> {
    let Syn(rti, _, up) = r.wholerow;
    let ok = s.whole_row_vars
        && !s.levels.is_empty()
        && rti > 0
        && r.row_typeid != catalog::pseudo::RECORD
        && r.row_format == parser::ast::CoercionForm::ImplicitCast
        && r.args.iter().enumerate().all(|(i, a)| match a {
            Expr::Var(v) => {
                v.varno == rti
                    && v.varlevelsup == up
                    && v.varattno as usize == i + 1
                    && v.varreturningtype == ReturningType::Default
            }
            Expr::Const(c) => c.value.is_none(),
            _ => false,
        });
    let first = r.args.iter().find_map(|a| match a {
        Expr::Var(v) => Some(v),
        _ => None,
    })?;
    ok.then(|| Var {
        varattno: 0,
        vartype: r.row_typeid,
        vartypmod: -1,
        varcollid: 0,
        ..first.clone()
    })
}

/// `nodeToString` of a Query of a SQL-standard function body (`RETURN`
/// if `is_return`).
pub fn query_to_string(
    cat: &catalog::CatalogSnapshot,
    q: &Query,
    is_return: bool,
) -> errors::Result<String> {
    let mut s = Out {
        cat: Some(cat),
        ..Out::default()
    };
    query(&mut s, q, is_return);
    Ok(s.s)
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

/// Whether entry `rti` of a rule action is its OLD or NEW placeholder.
pub(crate) fn rule_placeholder(q: &Query, rti: usize) -> bool {
    let named = |i: usize, n: &str| {
        q.rtable.get(i).is_some_and(|r| {
            r.eref.aliasname == n && r.alias.as_ref().is_some_and(|a| a.aliasname == n)
        })
    };
    rti <= 2 && named(0, "old") && named(1, "new")
}

/// `nodeToString` of a rule's actions (`pg_rewrite.ev_action`); `None`
/// is a NOTHING action, holding just `old_new` and reading what the
/// rule's `qual` reads.
pub fn rule_actions_to_string(
    cat: &catalog::CatalogSnapshot,
    actions: &[Option<Query>],
    old_new: &[RangeTblEntry],
    qual: Option<&Expr>,
) -> String {
    let mut s = Out {
        cat: Some(cat),
        rule: true,
        whole_row_vars: true,
        ..Out::default()
    };
    list(&mut s, actions, |s, a| match a {
        Some(q) => query(s, q, false),
        None => {
            let mut q = crate::analyze::empty_query(CmdType::Select);
            q.rtable = old_new.to_vec();
            if let Some(e) = qual {
                walk_expr(e, 0, &mut |e, d| {
                    if let Expr::Var(v) = e
                        && v.varlevelsup == d
                    {
                        s.extra_selected.push((v.varno, v.varattno));
                    }
                    true
                });
            }
            let start = s.s.len();
            query(s, &q, false);
            let head = "{QUERY :commandType 1 :querySource 0 :canSetTag true";
            if s.s[start..].starts_with(head) {
                s.s.replace_range(
                    start..start + head.len(),
                    "{QUERY :commandType 7 :querySource 0 :canSetTag false",
                );
            }
        }
    });
    s.s
}

/// `nodeToString` of a rule's action list (`pg_rewrite.ev_action`).
pub fn actions_to_string(cat: &catalog::CatalogSnapshot, qs: &[Query]) -> String {
    let mut s = Out {
        cat: Some(cat),
        whole_row_vars: true,
        ..Out::default()
    };
    list(&mut s, qs, |s, q| query(s, q, false));
    s.s
}
