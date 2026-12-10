//! The PL/pgSQL grammar (pl_gram.y) as recursive descent, with the
//! identifier classification of `plpgsql_yylex` and the compile-time
//! pieces of pl_comp.c it calls (variables, datums, `%TYPE`, conditions).
//!
//! SQL inside statements is not parsed here: it is collected as text
//! (`read_sql_construct`, `make_execsql_stmt`) and, if `check_syntax`
//! (validation), run through the core parser in the matching mode.
//! Errors point into the function body as an internal position (the
//! validator then moves them into the CREATE statement).

use crate::nodes::*;
use crate::scanner::{Kw, Lookup, Scanner, Tok, TokInfo};
use catalog::{CatalogSnapshot, SearchPath};
use errors::{Arg, Msg, PgError, Result, Severity, error, sqlstate};
use parser::RawParseMode;
use std::cell::RefCell;
use types::Oid;

pub const RECORD: Oid = 2249;
pub const REFCURSOR: Oid = 1790;
pub const INT4: Oid = 23;
pub const TEXT: Oid = 25;
pub const BOOL: Oid = 16;

pub const CURSOR_OPT_SCROLL: i32 = 0x0002;
pub const CURSOR_OPT_NO_SCROLL: i32 = 0x0004;
pub const CURSOR_OPT_FAST_PLAN: i32 = 0x0100;

/// The PL/pgSQL condition names and their SQLSTATEs (plerrcodes.h).
pub const EXCEPTION_LABELS: &[(&str, [u8; 5])] =
    include!(concat!(env!("OUT_DIR"), "/plerrcodes.rs"));

/// What the grammar needs to know about the function being compiled.
#[derive(Clone, Debug)]
pub struct FnProps {
    pub name: String,
    pub retset: bool,
    pub rettype: Oid,
    pub prokind: u8,
    pub out_param_varno: Option<Dno>,
    pub input_collation: Oid,
    pub resolve_option: Resolve,
    pub print_strict_params: bool,
    pub extra_warnings: u8,
    pub extra_errors: u8,
}

/// A FOR/FOREACH loop variable (`forvariable`).
struct ForVar {
    name: String,
    lineno: i32,
    loc: usize,
    scalar: Option<Dno>,
    row: Option<Dno>,
}

pub struct Compiler<'a> {
    pub cat: &'a CatalogSnapshot,
    pub sp: &'a SearchPath,
    pub sc: Scanner<'a>,
    pub lookup: Lookup,
    /// The last token yylex returned (`plpgsql_yytoken`, `yylloc`, `yyleng`).
    last: TokInfo,
    pub datums: Vec<Datum>,
    pub exprs: Vec<Expr>,
    pub ns: Vec<NsItem>,
    pub ns_top: Option<usize>,
    datums_last: usize,
    pub f: FnProps,
    pub check_syntax: bool,
}

/// The token at `t`'s place, for messages: its text.
fn tok_text<'s>(src: &'s str, t: &TokInfo) -> &'s str {
    src.get(t.loc..t.loc + t.len).unwrap_or("")
}

impl<'a> Compiler<'a> {
    pub fn new(cat: &'a CatalogSnapshot, sp: &'a SearchPath, src: &'a str, f: FnProps) -> Self {
        Compiler {
            cat,
            sp,
            sc: Scanner::new(src),
            lookup: Lookup::Normal,
            last: TokInfo {
                tok: Tok::Eof,
                loc: 0,
                len: 0,
            },
            datums: Vec::new(),
            exprs: Vec::new(),
            ns: Vec::new(),
            ns_top: None,
            datums_last: 0,
            f,
            check_syntax: false,
        }
    }

    fn src(&self) -> &'a str {
        self.sc.src
    }

    // ---- errors ----

    /// `parser_errposition(loc)`: an internal position into the body.
    pub fn errpos(&self, mut e: PgError, loc: usize) -> PgError {
        e.internal_position = Some(self.sc.char_pos(loc));
        e.internal_query = Some(self.src().to_string());
        e
    }

    /// `plpgsql_yyerror` at the last token.
    pub fn yyerror(&self, msg: &'static str) -> PgError {
        let t = &self.last;
        let src = self.src();
        let e = if t.loc >= src.len() {
            error!(sqlstate::SYNTAX_ERROR, "%s at end of input", Msg::new(msg))
        } else {
            error!(
                sqlstate::SYNTAX_ERROR,
                "%s at or near \"%s\"",
                Msg::new(msg),
                tok_text(src, t)
            )
        };
        self.errpos(e, t.loc)
    }

    fn syntax_error<T>(&self) -> Result<T> {
        Err(self.yyerror("syntax error"))
    }

    // ---- namespace (pl_funcs.c) ----

    pub fn ns_push(&mut self, label: Option<&str>, t: LabelType) {
        self.ns_additem(NsKind::Label(t), 0, label.unwrap_or(""));
    }

    pub fn ns_pop(&mut self) {
        let mut i = self.ns_top.expect("namespace");
        while !matches!(self.ns[i].kind, NsKind::Label(_)) {
            i = self.ns[i].prev.expect("label");
        }
        self.ns_top = self.ns[i].prev;
    }

    pub fn ns_additem(&mut self, kind: NsKind, itemno: Dno, name: &str) {
        self.ns.push(NsItem {
            kind,
            itemno,
            name: name.into(),
            prev: self.ns_top,
        });
        self.ns_top = Some(self.ns.len() - 1);
    }

    fn lookup1(&self, name: &str, local: bool) -> Option<NsItem> {
        ns_lookup(&self.ns, self.ns_top, local, name, None, None).map(|(i, _)| i.clone())
    }

    // ---- datums (pl_comp.c) ----

    pub fn adddatum(&mut self, d: Datum) -> Dno {
        self.datums.push(d);
        self.datums.len() - 1
    }

    /// `plpgsql_add_initdatums`: the variables declared since last call.
    fn add_initdatums(&mut self) -> Vec<Dno> {
        let v = (self.datums_last..self.datums.len())
            .filter(|&i| matches!(self.datums[i], Datum::Var(_) | Datum::Rec(_)))
            .collect();
        self.datums_last = self.datums.len();
        v
    }

    /// `plpgsql_build_variable`.
    pub fn build_variable(
        &mut self,
        refname: &str,
        lineno: i32,
        dtype: PlType,
        add2ns: bool,
    ) -> Result<Dno> {
        match dtype.ttype {
            TType::Scalar => {
                let dno = self.adddatum(Datum::Var(Var {
                    refname: refname.into(),
                    lineno,
                    isconst: false,
                    notnull: false,
                    default_val: None,
                    datatype: dtype,
                    cursor: None,
                }));
                if add2ns {
                    self.ns_additem(NsKind::Var, dno, refname);
                }
                Ok(dno)
            }
            TType::Rec => {
                let t = dtype.typoid;
                Ok(self.build_record(refname, lineno, Some(dtype), t, add2ns))
            }
            TType::Pseudo => Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "variable \"%s\" has pseudo-type %s",
                refname,
                self.format_type(dtype.typoid)
            )),
        }
    }

    /// `plpgsql_build_record`.
    pub fn build_record(
        &mut self,
        refname: &str,
        lineno: i32,
        dtype: Option<PlType>,
        rectypeid: Oid,
        add2ns: bool,
    ) -> Dno {
        let dno = self.adddatum(Datum::Rec(Rec {
            refname: refname.into(),
            lineno,
            isconst: false,
            notnull: false,
            default_val: None,
            datatype: dtype,
            rectypeid,
        }));
        if add2ns {
            self.ns_additem(NsKind::Rec, dno, refname);
        }
        dno
    }

    /// `plpgsql_build_recfield`: the (shared) datum for `rec.fldname`.
    fn build_recfield(&mut self, rec: Dno, fldname: &str) -> Dno {
        if let Some(i) = self.datums.iter().position(
            |d| matches!(d, Datum::RecField(f) if f.recparentno == rec && f.fieldname == fldname),
        ) {
            return i;
        }
        self.adddatum(Datum::RecField(RecField {
            fieldname: fldname.into(),
            recparentno: rec,
        }))
    }

    pub fn format_type(&self, t: Oid) -> String {
        query::analyze::format_type_be(self.cat, self.sp, t)
    }

    /// `plpgsql_build_datatype`.
    pub fn build_datatype(&self, typoid: Oid, typmod: i32, collation: Oid) -> Result<PlType> {
        let cat = self.cat;
        let t = cat.typ(typoid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for type %u", typoid
            )
        })?;
        if !t.typisdefined {
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "type \"%s\" is only a shell", &t.typname
            ));
        }
        let ttype = match t.typtype {
            b'b' | b'e' | b'r' | b'm' => TType::Scalar,
            b'c' => TType::Rec,
            b'd' if cat.typ(t.typbasetype).is_some_and(|b| b.typrelid != 0)
                || t.typbasetype == RECORD =>
            {
                TType::Rec
            }
            b'd' => TType::Scalar,
            _ if typoid == RECORD => TType::Rec,
            _ => TType::Pseudo,
        };
        let mut coll = t.typcollation;
        if collation != 0 && coll != 0 {
            coll = collation;
        }
        let typisarray = match t.typtype {
            b'b' => t.typelem != 0 && t.typlen == -1 && t.typstorage != b'p',
            b'd' => {
                t.typlen == -1
                    && t.typstorage != b'p'
                    && cat.element_type(cat.base_type(typoid)) != 0
            }
            _ => false,
        };
        if ttype == TType::Rec && typoid != RECORD {
            let base = cat.base_type(typoid);
            if cat.typ(base).is_none_or(|b| b.typrelid == 0) {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "type %s is not composite",
                    self.format_type(typoid)
                ));
            }
        }
        Ok(PlType {
            typname: t.typname.clone(),
            typoid,
            ttype,
            typlen: t.typlen,
            typbyval: t.typbyval,
            typtype: t.typtype,
            collation: coll,
            typisarray,
            atttypmod: typmod,
        })
    }

    /// `plpgsql_build_datatype_arrayof`.
    fn build_datatype_arrayof(&self, d: PlType) -> Result<PlType> {
        if d.typisarray {
            return Ok(d);
        }
        let arr = self.cat.typ(d.typoid).map_or(0, |t| t.typarray);
        if arr == 0 {
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "could not find array type for data type %s",
                self.format_type(d.typoid)
            ));
        }
        self.build_datatype(arr, d.atttypmod, d.collation)
    }

    fn datum_type(&self, dno: Dno) -> Option<PlType> {
        match &self.datums[dno] {
            Datum::Var(v) => Some(v.datatype.clone()),
            Datum::Rec(r) => r.datatype.clone(),
            _ => None,
        }
    }

    /// `plpgsql_parse_wordtype`.
    fn parse_wordtype(&self, ident: &str) -> Result<PlType> {
        if let Some(it) = self.lookup1(ident, false)
            && let Some(t) = self.datum_type(it.itemno)
        {
            return Ok(t);
        }
        Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "variable \"%s\" does not exist", ident
        ))
    }

    /// `plpgsql_parse_cwordtype`.
    fn parse_cwordtype(&self, idents: &[String]) -> Result<PlType> {
        let (rv, fld) = if idents.len() == 2 {
            if let Some((it, n)) = ns_lookup(
                &self.ns,
                self.ns_top,
                false,
                &idents[0],
                Some(&idents[1]),
                None,
            ) && (it.kind == NsKind::Var || (it.kind == NsKind::Rec && n == 2))
                && let Some(t) = self.datum_type(it.itemno)
            {
                return Ok(t);
            }
            (&idents[..1], &idents[1])
        } else {
            (&idents[..idents.len() - 1], idents.last().unwrap())
        };
        let relid = self.range_var_relid(rv)?;
        let relname = rv.last().unwrap();
        let Some(a) = self
            .cat
            .attribute_by_name(relid, fld)
            .filter(|a| !a.attisdropped)
        else {
            return Err(error!(
                sqlstate::UNDEFINED_COLUMN,
                "column \"%s\" of relation \"%s\" does not exist", fld, relname
            ));
        };
        self.build_datatype(a.atttypid, a.atttypmod, a.attcollation)
    }

    /// `RangeVarGetRelid` of a name list.
    fn range_var_relid(&self, names: &[String]) -> Result<Oid> {
        let (catname, schema, rel) = match names {
            [r] => (None, None, r),
            [s, r] => (None, Some(s.as_str()), r),
            [c, s, r] => (Some(c.as_str()), Some(s.as_str()), r),
            _ => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "improper qualified name (too many dotted names): %s",
                    names.join(".")
                ));
            }
        };
        Ok(self
            .cat
            .range_var_get_relid(self.sp, catname, schema, rel, false)?
            .expect("missing_ok is false"))
    }

    /// `plpgsql_parse_wordrowtype` / `plpgsql_parse_cwordrowtype`.
    fn parse_rowtype(&self, names: &[String]) -> Result<PlType> {
        let relid = if names.len() == 1 {
            match self.cat.relname_get_relid(self.sp, &names[0]) {
                Some(r) => r,
                None => {
                    return Err(error!(
                        sqlstate::UNDEFINED_TABLE,
                        "relation \"%s\" does not exist", &names[0]
                    ));
                }
            }
        } else {
            self.range_var_relid(names)?
        };
        let typ = self.cat.rel(relid).map_or(0, |r| r.reltype);
        if typ == 0 {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "relation \"%s\" does not have a composite type",
                names.last().unwrap()
            ));
        }
        self.build_datatype(typ, -1, 0)
    }

    /// `get_collation_oid`.
    fn collation_oid(&self, names: &[String]) -> Result<Oid> {
        let (nsps, name): (Vec<Oid>, &String) = match names {
            [n] => {
                let mut v = self.sp.path.clone();
                v.push(11);
                (v, n)
            }
            [s, n] => (
                vec![
                    self.cat
                        .lookup_explicit_namespace(self.sp, s, false)?
                        .unwrap_or(0),
                ],
                n,
            ),
            _ => (Vec::new(), names.last().unwrap()),
        };
        for nsp in nsps {
            for enc in [6, -1] {
                if let Some(c) = self.cat.collation_by_name(name, enc, nsp) {
                    return Ok(c.oid);
                }
            }
        }
        Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "collation \"%s\" for encoding \"%s\" does not exist",
            names.join("."),
            "UTF8"
        ))
    }

    /// `parse_datatype`: a type name from the source text at `loc`.
    fn parse_datatype(&self, s: &str, loc: usize) -> Result<PlType> {
        let transpose = |mut e: PgError| {
            let base = self.sc.char_pos(loc);
            e.internal_position = Some(match e.position.take() {
                Some(p) if p > 0 => base + p - 1,
                _ => base,
            });
            e.internal_query = Some(self.src().to_string());
            e
        };
        let tn = parser::raw_parse_type_name(s, Default::default()).map_err(|e| {
            transpose(crate::add_context(
                e,
                Msg {
                    id: "invalid type name \"%s\"",
                    args: vec![Arg::from(s)],
                },
            ))
        })?;
        let (t, typmod) = query::analyze::type_name_type_id_and_mod(self.cat, self.sp, s, &tn)
            .map_err(|mut e| {
                e.position = None;
                transpose(e)
            })?;
        self.build_datatype(t, typmod, self.f.input_collation)
            .map_err(transpose)
    }

    /// `plpgsql_recognize_err_condition`.
    pub fn recognize_err_condition(condname: &str, allow_sqlstate: bool) -> Result<[u8; 5]> {
        if allow_sqlstate && valid_sqlstate(condname) {
            return Ok(condname.as_bytes().try_into().unwrap());
        }
        EXCEPTION_LABELS
            .iter()
            .find(|(l, _)| *l == condname)
            .map(|(_, s)| *s)
            .ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "unrecognized exception condition \"%s\"", condname
                )
            })
    }

    /// `plpgsql_parse_err_condition`.
    fn parse_err_condition(condname: &str) -> Result<Vec<Condition>> {
        if condname == "others" {
            return Ok(vec![Condition::Others]);
        }
        let v: Vec<Condition> = EXCEPTION_LABELS
            .iter()
            .filter(|(l, _)| *l == condname)
            .map(|(_, s)| Condition::State(*s))
            .rev()
            .collect();
        if v.is_empty() {
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "unrecognized exception condition \"%s\"", condname
            ));
        }
        Ok(v)
    }

    // ---- the scanner interface (plpgsql_yylex) ----

    fn at_stmt_start(&self) -> bool {
        matches!(
            self.last.tok,
            Tok::Char(';') | Tok::Kw(Kw::BEGIN | Kw::THEN | Kw::ELSE | Kw::LOOP)
        )
    }

    fn ident_of(t: &Tok) -> Option<String> {
        match t {
            Tok::Ident(s) | Tok::Param(s) => Some(s.clone()),
            _ => None,
        }
    }

    /// `plpgsql_yylex`.
    pub fn yylex(&mut self) -> Result<TokInfo> {
        let mut t1 = self.sc.internal()?;
        if let Some(w1) = Self::ident_of(&t1.tok) {
            let quoted = self.src()[t1.loc..].starts_with('"');
            let t2 = self.sc.internal()?;
            if t2.tok == Tok::Char('.') {
                let t3 = self.sc.internal()?;
                if let Tok::Ident(w2) = &t3.tok {
                    let w2 = w2.clone();
                    let t4 = self.sc.internal()?;
                    if t4.tok == Tok::Char('.') {
                        let t5 = self.sc.internal()?;
                        if let Tok::Ident(w3) = &t5.tok {
                            let w3 = w3.clone();
                            t1.tok = self.parse_tripword(w1, w2, w3);
                            t1.len = t5.loc - t1.loc + t5.len;
                        } else {
                            self.sc.push_back(t5);
                            self.sc.push_back(t4);
                            t1.tok = self.parse_dblword(w1, w2);
                            t1.len = t3.loc - t1.loc + t3.len;
                        }
                    } else {
                        self.sc.push_back(t4);
                        t1.tok = self.parse_dblword(w1, w2);
                        t1.len = t3.loc - t1.loc + t3.len;
                    }
                } else {
                    self.sc.push_back(t3);
                    self.sc.push_back(t2);
                    t1.tok = self.parse_word(w1, quoted, true);
                }
            } else {
                let lookup = !self.at_stmt_start()
                    || matches!(t2.tok, Tok::Char('=' | '[') | Tok::ColonEquals);
                self.sc.push_back(t2);
                t1.tok = self.parse_word(w1, quoted, lookup);
            }
        }
        self.last = t1.clone();
        Ok(t1)
    }

    fn push_back(&mut self, t: TokInfo) {
        self.sc.push_back(t);
    }

    /// `plpgsql_peek`.
    fn peek(&mut self) -> Result<Tok> {
        let t = self.sc.internal()?;
        let k = t.tok.clone();
        self.sc.push_back(t);
        Ok(k)
    }

    /// `plpgsql_parse_word`, then unreserved keywords.
    fn parse_word(&mut self, w: String, quoted: bool, lookup: bool) -> Tok {
        if lookup
            && self.lookup == Lookup::Normal
            && let Some(it) = self.lookup1(&w, false)
        {
            return Tok::Datum {
                dno: it.itemno,
                ident: Some(w),
                quoted,
                idents: Vec::new(),
            };
        }
        if !quoted && let Some(k) = Kw::unreserved_lookup(&w) {
            return Tok::Kw(k);
        }
        Tok::Word { ident: w, quoted }
    }

    /// `plpgsql_parse_dblword`.
    fn parse_dblword(&mut self, w1: String, w2: String) -> Tok {
        if self.lookup != Lookup::Declare
            && let Some((it, n)) = ns_lookup(&self.ns, self.ns_top, false, &w1, Some(&w2), None)
                .map(|(i, n)| (i.clone(), n))
        {
            match it.kind {
                NsKind::Var => {
                    return Tok::Datum {
                        dno: it.itemno,
                        ident: None,
                        quoted: false,
                        idents: vec![w1, w2],
                    };
                }
                NsKind::Rec => {
                    let dno = if n == 1 {
                        self.build_recfield(it.itemno, &w2)
                    } else {
                        it.itemno
                    };
                    return Tok::Datum {
                        dno,
                        ident: None,
                        quoted: false,
                        idents: vec![w1, w2],
                    };
                }
                NsKind::Label(_) => {}
            }
        }
        Tok::CWord(vec![w1, w2])
    }

    /// `plpgsql_parse_tripword`.
    fn parse_tripword(&mut self, w1: String, w2: String, w3: String) -> Tok {
        if self.lookup != Lookup::Declare
            && let Some((it, n)) =
                ns_lookup(&self.ns, self.ns_top, false, &w1, Some(&w2), Some(&w3))
                    .map(|(i, n)| (i.clone(), n))
            && it.kind == NsKind::Rec
        {
            let (dno, idents) = if n == 1 {
                (self.build_recfield(it.itemno, &w2), vec![w1, w2])
            } else {
                (self.build_recfield(it.itemno, &w3), vec![w1, w2, w3])
            };
            return Tok::Datum {
                dno,
                ident: None,
                quoted: false,
                idents,
            };
        }
        Tok::CWord(vec![w1, w2, w3])
    }

    /// `tok_is_keyword`.
    fn tok_is_keyword(t: &Tok, kw: Kw) -> bool {
        match t {
            Tok::Kw(k) => *k == kw,
            Tok::Datum {
                ident: Some(i),
                quoted: false,
                ..
            } => i == kw.text(),
            _ => false,
        }
    }

    fn word_is_not_variable(&self, name: &str, loc: usize) -> PgError {
        self.errpos(
            error!(
                sqlstate::SYNTAX_ERROR,
                "\"%s\" is not a known variable", name
            ),
            loc,
        )
    }

    /// `current_token_is_not_variable`.
    fn current_token_is_not_variable(&self, t: &TokInfo) -> PgError {
        match &t.tok {
            Tok::Word { ident, .. } => self.word_is_not_variable(ident, t.loc),
            Tok::CWord(ids) => self.word_is_not_variable(&ids.join("."), t.loc),
            _ => self.yyerror("syntax error"),
        }
    }

    fn name_of_datum(t: &Tok) -> String {
        match t {
            Tok::Datum { ident: Some(i), .. } => i.clone(),
            Tok::Datum { idents, .. } => idents.join("."),
            _ => String::new(),
        }
    }

    // ---- expressions ----

    fn make_expr(&mut self, query: String, mode: RawParseMode) -> ExprId {
        self.exprs.push(Expr {
            query,
            mode,
            ns: self.ns_top,
            target_param: None,
            plan: RefCell::new(None),
            simple_in_use: Default::default(),
        });
        self.exprs.len() - 1
    }

    /// `check_sql_expr`: a syntax check of SQL text from `loc`.
    fn check_sql_expr(&mut self, id: ExprId, loc: usize) -> Result<()> {
        if !self.check_syntax {
            return Ok(());
        }
        let (q, mode) = (self.exprs[id].query.clone(), self.exprs[id].mode);
        self.check_sql(&q, mode, loc)
    }

    fn check_sql(&mut self, q: &str, mode: RawParseMode, loc: usize) -> Result<()> {
        if !self.check_syntax {
            return Ok(());
        }
        let mut notices = Vec::new();
        let r = parser::raw_parser_mode(q, mode, Default::default(), &mut notices);
        self.sc.notices.extend(notices);
        r.map(|_| ()).map_err(|mut e| {
            let base = self.sc.char_pos(loc);
            e.internal_position = Some(match e.position.take() {
                Some(p) if p > 0 => base + p - 1,
                _ => base,
            });
            e.internal_query = Some(self.src().to_string());
            e
        })
    }

    /// `read_sql_construct`: tokens up to one of the terminators, as text.
    /// Returns the expression, its start and the terminator.
    #[allow(clippy::too_many_arguments)]
    fn read_sql_construct(
        &mut self,
        until: &[Tok],
        expected: &str,
        mode: RawParseMode,
        isexpression: bool,
        valid_sql: bool,
    ) -> Result<(ExprId, usize, TokInfo)> {
        let save = self.lookup;
        self.lookup = Lookup::Expr;
        let mut start: Option<usize> = None;
        let mut end = 0usize;
        let mut parenlevel = 0i32;
        let term = loop {
            let t = self.yylex()?;
            start.get_or_insert(t.loc);
            if parenlevel == 0 && until.contains(&t.tok) {
                break t;
            }
            match t.tok {
                Tok::Char('(' | '[') => parenlevel += 1,
                Tok::Char(')' | ']') => {
                    parenlevel -= 1;
                    if parenlevel < 0 {
                        self.lookup = save;
                        return Err(self.yyerror("mismatched parentheses"));
                    }
                }
                _ => {}
            }
            if matches!(t.tok, Tok::Eof | Tok::Char(';')) {
                self.lookup = save;
                if parenlevel != 0 {
                    return Err(self.yyerror("mismatched parentheses"));
                }
                let e = if isexpression {
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "missing \"%s\" at end of SQL expression", expected
                    )
                } else {
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "missing \"%s\" at end of SQL statement", expected
                    )
                };
                return Err(self.errpos(e, t.loc));
            }
            end = t.loc + t.len;
        };
        self.lookup = save;
        let start = start.unwrap_or(0);
        if start >= end {
            return Err(self.yyerror(if isexpression {
                "missing expression"
            } else {
                "missing SQL statement"
            }));
        }
        let id = self.make_expr(self.src()[start..end].to_string(), mode);
        if valid_sql {
            self.check_sql_expr(id, start)?;
        }
        Ok((id, start, term))
    }

    fn read_sql_expression(&mut self, until: Tok, expected: &str) -> Result<ExprId> {
        Ok(self
            .read_sql_construct(&[until], expected, RawParseMode::PlpgsqlExpr, true, true)?
            .0)
    }

    fn read_sql_expression2(
        &mut self,
        until: Tok,
        until2: Tok,
        expected: &str,
    ) -> Result<(ExprId, Tok)> {
        let (e, _, t) = self.read_sql_construct(
            &[until, until2],
            expected,
            RawParseMode::PlpgsqlExpr,
            true,
            true,
        )?;
        Ok((e, t.tok))
    }

    fn read_sql_stmt(&mut self) -> Result<ExprId> {
        Ok(self
            .read_sql_construct(&[Tok::Char(';')], ";", RawParseMode::Default, false, true)?
            .0)
    }

    /// `mark_expr_as_assignment_source`.
    fn mark_assignment_source(&mut self, e: ExprId, target: Dno) {
        if matches!(self.datums[target], Datum::Var(_)) {
            self.exprs[e].target_param = Some(target);
        }
    }

    // ---- the grammar ----

    /// pl_function: comp_options pl_block opt_semi
    pub fn pl_function(&mut self) -> Result<Stmt> {
        let mut t = self.yylex()?;
        while t.tok == Tok::Char('#') {
            let o = self.yylex()?;
            if Self::tok_is_keyword(&o.tok, Kw::OPTION) {
                let d = self.yylex()?;
                if !Self::tok_is_keyword(&d.tok, Kw::DUMP) {
                    return self.syntax_error();
                }
            } else if Self::tok_is_keyword(&o.tok, Kw::PRINT_STRICT_PARAMS) {
                let v = self.yylex()?;
                let val = match &v.tok {
                    Tok::Word { ident, .. } => ident.clone(),
                    t if t.unreserved_kw().is_some() => t.unreserved_kw().unwrap().text().into(),
                    _ => return self.syntax_error(),
                };
                match val.as_str() {
                    "on" => self.f.print_strict_params = true,
                    "off" => self.f.print_strict_params = false,
                    _ => {
                        return Err(error!(
                            sqlstate::INTERNAL_ERROR,
                            "unrecognized print_strict_params option %s", val
                        ));
                    }
                }
            } else if Self::tok_is_keyword(&o.tok, Kw::VARIABLE_CONFLICT) {
                let v = self.yylex()?;
                self.f.resolve_option = if Self::tok_is_keyword(&v.tok, Kw::ERROR) {
                    Resolve::Error
                } else if Self::tok_is_keyword(&v.tok, Kw::USE_VARIABLE) {
                    Resolve::Variable
                } else if Self::tok_is_keyword(&v.tok, Kw::USE_COLUMN) {
                    Resolve::Column
                } else {
                    return self.syntax_error();
                };
            } else {
                return self.syntax_error();
            }
            t = self.yylex()?;
        }
        let (block, lineno) = self.pl_block(t)?;
        let mut t = self.yylex()?;
        if t.tok == Tok::Char(';') {
            t = self.yylex()?;
        }
        if t.tok != Tok::Eof {
            return self.syntax_error();
        }
        Ok(self.mk(lineno, StmtKind::Block(block)))
    }

    /// pl_block: decl_sect K_BEGIN proc_sect exception_sect K_END opt_label.
    /// `t` is its first token (a label, DECLARE or BEGIN). The block and
    /// the line of its BEGIN.
    fn pl_block(&mut self, t: TokInfo) -> Result<(Block, i32)> {
        let (label, t) = self.opt_label_head(t)?;
        self.pl_block_rest(label, t)
    }

    /// `<< any_identifier >>` if `t` opens one: the label and the token
    /// after it.
    fn opt_label_head(&mut self, t: TokInfo) -> Result<(Option<String>, TokInfo)> {
        if t.tok != Tok::LessLess {
            return Ok((None, t));
        }
        let l = self.any_identifier()?;
        if self.yylex()?.tok != Tok::GreaterGreater {
            return self.syntax_error();
        }
        Ok((Some(l), self.yylex()?))
    }

    /// any_identifier: T_WORD | unreserved_keyword | T_DATUM (one name).
    fn any_identifier(&mut self) -> Result<String> {
        let t = self.yylex()?;
        self.any_identifier_of(&t)
    }

    fn any_identifier_of(&self, t: &TokInfo) -> Result<String> {
        match &t.tok {
            Tok::Word { ident, .. } => Ok(ident.clone()),
            Tok::Datum { ident: Some(i), .. } => Ok(i.clone()),
            tok => match tok.unreserved_kw() {
                Some(k) => Ok(k.text().into()),
                None => self.syntax_error(),
            },
        }
    }

    /// opt_label before ';' (END [label], END LOOP [label]): the label and
    /// its location.
    fn opt_label(&mut self) -> Result<(Option<String>, usize)> {
        let t = self.yylex()?;
        match &t.tok {
            Tok::Word { .. } | Tok::Datum { .. } => Ok((Some(self.any_identifier_of(&t)?), t.loc)),
            k if k.unreserved_kw().is_some() => Ok((Some(self.any_identifier_of(&t)?), t.loc)),
            _ => {
                let loc = t.loc;
                self.push_back(t);
                Ok((None, loc))
            }
        }
    }

    /// `check_labels`.
    fn check_labels(&self, start: Option<&str>, end: Option<&str>, loc: usize) -> Result<()> {
        if let Some(end) = end {
            let Some(start) = start else {
                return Err(self.errpos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "end label \"%s\" specified for unlabeled block", end
                    ),
                    loc,
                ));
            };
            if start != end {
                return Err(self.errpos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "end label \"%s\" differs from block's label \"%s\"", end, start
                    ),
                    loc,
                ));
            }
        }
        Ok(())
    }

    /// decl_varname: T_WORD | unreserved_keyword, not yet declared in this
    /// block.
    fn decl_varname(&mut self, t: &TokInfo) -> Result<(String, i32)> {
        let name = match &t.tok {
            Tok::Word { ident, .. } => ident.clone(),
            tok => match tok.unreserved_kw() {
                Some(k) => k.text().to_string(),
                None => return self.syntax_error(),
            },
        };
        let lineno = self.sc.lineno(t.loc);
        if self.lookup1(&name, true).is_some() {
            return Err(self.yyerror("duplicate declaration"));
        }
        let shadow = crate::comp::XCHECK_SHADOWVAR;
        if (self.f.extra_warnings | self.f.extra_errors) & shadow != 0
            && self.lookup1(&name, false).is_some()
        {
            let sev = if self.f.extra_errors & shadow != 0 {
                Severity::Error
            } else {
                Severity::Warning
            };
            let e = self.errpos(
                PgError::new(
                    sev,
                    sqlstate::DUPLICATE_ALIAS,
                    "variable \"%s\" shadows a previously defined variable",
                    vec![Arg::from(name.as_str())],
                ),
                t.loc,
            );
            if sev == Severity::Error {
                return Err(e);
            }
            self.sc.notices.push(e);
        }
        Ok((name, lineno))
    }

    /// decl_statement, from its first token.
    fn decl_statement(&mut self, t: TokInfo) -> Result<()> {
        let (name, lineno) = self.decl_varname(&t)?;
        let mut t = self.yylex()?;
        if Self::tok_is_keyword(&t.tok, Kw::ALIAS) {
            if self.yylex()?.tok != Tok::Kw(Kw::FOR) {
                return self.syntax_error();
            }
            let a = self.yylex()?;
            let it = match &a.tok {
                Tok::Word { ident, .. } => self
                    .lookup1(ident, false)
                    .ok_or_else(|| (ident.clone(), a.loc)),
                Tok::CWord(ids) if ids.len() <= 3 => ns_lookup(
                    &self.ns,
                    self.ns_top,
                    false,
                    &ids[0],
                    ids.get(1).map(String::as_str),
                    ids.get(2).map(String::as_str),
                )
                .map(|(i, _)| i.clone())
                .ok_or_else(|| (ids.join("."), a.loc)),
                tok if tok.unreserved_kw().is_some() => {
                    let k = tok.unreserved_kw().unwrap().text();
                    self.lookup1(k, false).ok_or_else(|| (k.to_string(), a.loc))
                }
                _ => return self.syntax_error(),
            };
            let it = match it {
                Ok(i) => i,
                Err((n, loc)) => {
                    return Err(self.errpos(
                        error!(
                            sqlstate::UNDEFINED_OBJECT,
                            "variable \"%s\" does not exist", n
                        ),
                        loc,
                    ));
                }
            };
            if self.yylex()?.tok != Tok::Char(';') {
                return self.syntax_error();
            }
            self.ns_additem(it.kind, it.itemno, &name);
            return Ok(());
        }
        // opt_scrollable K_CURSOR
        let mut scroll = None;
        if Self::tok_is_keyword(&t.tok, Kw::NO) {
            let s = self.yylex()?;
            if !Self::tok_is_keyword(&s.tok, Kw::SCROLL) {
                return self.syntax_error();
            }
            scroll = Some(CURSOR_OPT_NO_SCROLL);
            t = self.yylex()?;
        } else if Self::tok_is_keyword(&t.tok, Kw::SCROLL) {
            scroll = Some(CURSOR_OPT_SCROLL);
            t = self.yylex()?;
        }
        if scroll.is_some() || Self::tok_is_keyword(&t.tok, Kw::CURSOR) {
            if !Self::tok_is_keyword(&t.tok, Kw::CURSOR) {
                return self.syntax_error();
            }
            return self.decl_cursor(name, lineno, scroll.unwrap_or(0));
        }
        let isconst = Self::tok_is_keyword(&t.tok, Kw::CONSTANT);
        if isconst {
            t = self.yylex()?;
        }
        let mut dtype = self.read_datatype(t)?;
        let mut t = self.yylex()?;
        let mut coll = None;
        if Self::tok_is_keyword(&t.tok, Kw::COLLATE) {
            let at = t.loc;
            let c = self.yylex()?;
            let names = match &c.tok {
                Tok::Word { ident, .. } => vec![ident.clone()],
                Tok::CWord(ids) => ids.clone(),
                tok if tok.unreserved_kw().is_some() => {
                    vec![tok.unreserved_kw().unwrap().text().to_string()]
                }
                _ => return self.syntax_error(),
            };
            coll = Some((self.collation_oid(&names)?, at));
            t = self.yylex()?;
        }
        let mut notnull = None;
        if t.tok == Tok::Kw(Kw::NOT) {
            let at = t.loc;
            if self.yylex()?.tok != Tok::Kw(Kw::NULL) {
                return self.syntax_error();
            }
            notnull = Some(at);
            t = self.yylex()?;
        }
        let default_val = match &t.tok {
            Tok::Char(';') => None,
            Tok::Char('=') | Tok::ColonEquals => {
                Some(self.read_sql_expression(Tok::Char(';'), ";")?)
            }
            tok if Self::tok_is_keyword(tok, Kw::DEFAULT) => {
                Some(self.read_sql_expression(Tok::Char(';'), ";")?)
            }
            _ => return self.syntax_error(),
        };
        if let Some((c, at)) = coll {
            if dtype.collation == 0 {
                return Err(self.errpos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "collations are not supported by type %s",
                        self.format_type(dtype.typoid)
                    ),
                    at,
                ));
            }
            dtype.collation = c;
        }
        let dno = self.build_variable(&name, lineno, dtype, true)?;
        if let Some(at) = notnull
            && default_val.is_none()
        {
            return Err(self.errpos(
                error!(
                    sqlstate::NULL_VALUE_NOT_ALLOWED,
                    "variable \"%s\" must have a default value, since it's declared NOT NULL",
                    &name
                ),
                at,
            ));
        }
        match &mut self.datums[dno] {
            Datum::Var(v) => {
                v.isconst = isconst;
                v.notnull = notnull.is_some();
                v.default_val = default_val;
            }
            Datum::Rec(r) => {
                r.isconst = isconst;
                r.notnull = notnull.is_some();
                r.default_val = default_val;
            }
            _ => {}
        }
        if let Some(e) = default_val {
            self.mark_assignment_source(e, dno);
        }
        Ok(())
    }

    /// The cursor form of decl_statement, after K_CURSOR.
    fn decl_cursor(&mut self, name: String, lineno: i32, scroll: i32) -> Result<()> {
        self.ns_push(Some(&name), LabelType::Other);
        let mut t = self.yylex()?;
        let mut argrow = None;
        if t.tok == Tok::Char('(') {
            let open = t.loc;
            let mut args = Vec::new();
            loop {
                let a = self.yylex()?;
                let (aname, alineno) = self.decl_varname(&a)?;
                let at = self.yylex()?;
                let dt = self.read_datatype(at)?;
                let dno = self.build_variable(&aname, alineno, dt, true)?;
                args.push((aname, dno));
                let sep = self.yylex()?;
                match sep.tok {
                    Tok::Char(',') => continue,
                    Tok::Char(')') => break,
                    _ => return self.syntax_error(),
                }
            }
            let lineno = self.sc.lineno(open);
            argrow = Some(self.adddatum(Datum::Row(Row {
                refname: "(unnamed row)".into(),
                lineno,
                fieldnames: args.iter().map(|a| a.0.clone()).collect(),
                varnos: args.iter().map(|a| a.1).collect(),
            })));
            t = self.yylex()?;
        }
        if !(Self::tok_is_keyword(&t.tok, Kw::IS) || t.tok == Tok::Kw(Kw::FOR)) {
            return self.syntax_error();
        }
        let query = self.read_sql_stmt()?;
        self.ns_pop();
        let dt = self.build_datatype(REFCURSOR, -1, 0)?;
        let dno = self.build_variable(&name, lineno, dt, true)?;
        if let Datum::Var(v) = &mut self.datums[dno] {
            v.cursor = Some(CursorDecl {
                query,
                argrow,
                options: CURSOR_OPT_FAST_PLAN | scroll,
            });
        }
        Ok(())
    }

    /// `read_datatype`, from its first token; the token after the type
    /// is pushed back.
    fn read_datatype(&mut self, mut t: TokInfo) -> Result<PlType> {
        let start = t.loc;
        let names = match &t.tok {
            Tok::Word { ident, .. } => Some(vec![ident.clone()]),
            Tok::CWord(ids) => Some(ids.clone()),
            tok if tok.unreserved_kw().is_some() => {
                Some(vec![tok.unreserved_kw().unwrap().text().to_string()])
            }
            _ => None,
        };
        let mut result = None;
        if let Some(names) = names {
            t = self.yylex()?;
            if t.tok == Tok::Char('%') {
                t = self.yylex()?;
                if Self::tok_is_keyword(&t.tok, Kw::TYPE) {
                    result = Some(if names.len() == 1 {
                        self.parse_wordtype(&names[0])?
                    } else {
                        self.parse_cwordtype(&names)?
                    });
                } else if Self::tok_is_keyword(&t.tok, Kw::ROWTYPE) {
                    result = Some(self.parse_rowtype(&names)?);
                }
            }
        }
        if let Some(r) = result {
            let mut is_array = false;
            t = self.yylex()?;
            if Self::tok_is_keyword(&t.tok, Kw::ARRAY) {
                is_array = true;
                t = self.yylex()?;
            }
            while t.tok == Tok::Char('[') {
                is_array = true;
                t = self.yylex()?;
                if matches!(t.tok, Tok::IConst(_)) {
                    t = self.yylex()?;
                }
                if t.tok != Tok::Char(']') {
                    return Err(self.yyerror("syntax error, expected \"]\""));
                }
                t = self.yylex()?;
            }
            self.push_back(t);
            return if is_array {
                self.build_datatype_arrayof(r)
            } else {
                Ok(r)
            };
        }
        let mut parenlevel = 0;
        while t.tok != Tok::Char(';') {
            if t.tok == Tok::Eof {
                return Err(self.yyerror(if parenlevel != 0 {
                    "mismatched parentheses"
                } else {
                    "incomplete data type declaration"
                }));
            }
            if matches!(t.tok, Tok::Kw(Kw::NOT) | Tok::Char('=') | Tok::ColonEquals)
                || Self::tok_is_keyword(&t.tok, Kw::COLLATE)
                || Self::tok_is_keyword(&t.tok, Kw::DEFAULT)
            {
                break;
            }
            if matches!(t.tok, Tok::Char(',' | ')')) && parenlevel == 0 {
                break;
            }
            match t.tok {
                Tok::Char('(') => parenlevel += 1,
                Tok::Char(')') => parenlevel -= 1,
                _ => {}
            }
            t = self.yylex()?;
        }
        let name = self.src()[start..t.loc].to_string();
        if name.is_empty() {
            return Err(self.yyerror("missing data type declaration"));
        }
        let r = self.parse_datatype(&name, start)?;
        self.push_back(t);
        Ok(r)
    }

    /// proc_sect: statements until a token that can't start one (returned).
    fn proc_sect(&mut self) -> Result<(Vec<Stmt>, TokInfo)> {
        let mut v = Vec::new();
        loop {
            let t = self.yylex()?;
            match self.proc_stmt(t)? {
                Ok(Some(s)) => v.push(s),
                Ok(None) => {}
                Err(t) => return Ok((v, t)),
            }
        }
    }

    /// proc_stmt from its first token: `Err(t)` if `t` starts none.
    fn proc_stmt(&mut self, t: TokInfo) -> Result<std::result::Result<Option<Stmt>, TokInfo>> {
        errors::check_stack_depth()?;
        let loc = t.loc;
        let s = match &t.tok {
            Tok::Kw(Kw::BEGIN | Kw::DECLARE) => {
                let (b, lineno) = self.pl_block(t)?;
                self.expect(';')?;
                self.mk(lineno, StmtKind::Block(b))
            }
            Tok::LessLess => {
                let (label, n) = self.opt_label_head(t)?;
                match &n.tok {
                    Tok::Kw(Kw::BEGIN | Kw::DECLARE) => {
                        let (b, lineno) = self.pl_block_rest(label, n)?;
                        self.expect(';')?;
                        self.mk(lineno, StmtKind::Block(b))
                    }
                    Tok::Kw(Kw::WHILE | Kw::FOR | Kw::FOREACH | Kw::LOOP) => {
                        self.ns_push(Some(&label.clone().unwrap()), LabelType::Loop);
                        self.loop_stmt(label, n)?
                    }
                    _ => return self.syntax_error(),
                }
            }
            Tok::Kw(Kw::WHILE | Kw::FOR | Kw::FOREACH | Kw::LOOP) => {
                self.ns_push(None, LabelType::Loop);
                self.loop_stmt(None, t)?
            }
            Tok::Datum { .. } => self.stmt_assign(t)?,
            Tok::Kw(Kw::IF) => self.stmt_if(loc)?,
            Tok::Kw(Kw::CASE) => self.stmt_case(loc)?,
            Tok::Kw(Kw::EXIT | Kw::CONTINUE) => self.stmt_exit(t)?,
            Tok::Kw(Kw::RETURN) => self.stmt_return(loc)?,
            Tok::Kw(Kw::RAISE) => self.stmt_raise(loc)?,
            Tok::Kw(Kw::ASSERT) => self.stmt_assert(loc)?,
            Tok::Kw(Kw::IMPORT | Kw::INSERT | Kw::MERGE) => {
                let first = t.tok.clone();
                self.make_execsql_stmt(first, loc)?
            }
            Tok::Word { .. } | Tok::CWord(_) => {
                let n = self.peek()?;
                if matches!(n, Tok::Char('=' | '[' | '.') | Tok::ColonEquals) {
                    return Err(self.current_token_is_not_variable(&t));
                }
                let first = t.tok.clone();
                self.make_execsql_stmt(first, loc)?
            }
            Tok::Kw(Kw::EXECUTE) => self.stmt_dynexecute(loc)?,
            Tok::Kw(Kw::PERFORM) => self.stmt_perform(t)?,
            Tok::Kw(Kw::CALL | Kw::DO) => {
                let is_call = t.tok == Tok::Kw(Kw::CALL);
                self.push_back(t);
                let expr = self.read_sql_stmt()?;
                let lineno = self.sc.lineno(loc);
                self.mk(lineno, StmtKind::Call { expr, is_call })
            }
            Tok::Kw(Kw::GET) => self.stmt_getdiag(loc)?,
            Tok::Kw(Kw::OPEN) => self.stmt_open(loc)?,
            Tok::Kw(Kw::FETCH | Kw::MOVE) => self.stmt_fetch(t)?,
            Tok::Kw(Kw::CLOSE) => {
                let curvar = self.cursor_variable()?;
                self.expect(';')?;
                let lineno = self.sc.lineno(loc);
                self.mk(lineno, StmtKind::Close { curvar })
            }
            Tok::Kw(Kw::NULL) => {
                self.expect(';')?;
                return Ok(Ok(None));
            }
            Tok::Kw(Kw::COMMIT | Kw::ROLLBACK) => {
                let commit = t.tok == Tok::Kw(Kw::COMMIT);
                let mut n = self.yylex()?;
                let mut chain = false;
                if Self::tok_is_keyword(&n.tok, Kw::AND) {
                    n = self.yylex()?;
                    if Self::tok_is_keyword(&n.tok, Kw::NO) {
                        n = self.yylex()?;
                    } else {
                        chain = true;
                    }
                    if !Self::tok_is_keyword(&n.tok, Kw::CHAIN) {
                        return self.syntax_error();
                    }
                    n = self.yylex()?;
                }
                if n.tok != Tok::Char(';') {
                    return self.syntax_error();
                }
                let lineno = self.sc.lineno(loc);
                self.mk(
                    lineno,
                    if commit {
                        StmtKind::Commit { chain }
                    } else {
                        StmtKind::Rollback { chain }
                    },
                )
            }
            _ => return Ok(Err(t)),
        };
        Ok(Ok(Some(s)))
    }

    fn mk(&self, lineno: i32, kind: StmtKind) -> Stmt {
        Stmt { lineno, kind }
    }

    fn expect(&mut self, c: char) -> Result<TokInfo> {
        let t = self.yylex()?;
        if t.tok != Tok::Char(c) {
            return self.syntax_error();
        }
        Ok(t)
    }

    /// pl_block after its label: from DECLARE or BEGIN.
    fn pl_block_rest(&mut self, label: Option<String>, t: TokInfo) -> Result<(Block, i32)> {
        self.ns_push(label.as_deref(), LabelType::Block);
        self.lookup = Lookup::Normal;
        let mut initvarnos = Vec::new();
        let mut t = t;
        if Self::tok_is_keyword(&t.tok, Kw::DECLARE) {
            self.add_initdatums();
            self.lookup = Lookup::Declare;
            t = self.yylex()?;
            loop {
                match &t.tok {
                    Tok::Kw(Kw::BEGIN) => break,
                    Tok::Kw(Kw::DECLARE) => {}
                    Tok::LessLess => {
                        let at = t.loc;
                        self.any_identifier()?;
                        if self.yylex()?.tok != Tok::GreaterGreater {
                            return self.syntax_error();
                        }
                        return Err(self.errpos(
                            error!(
                                sqlstate::SYNTAX_ERROR,
                                "block label must be placed before DECLARE, not after"
                            ),
                            at,
                        ));
                    }
                    _ => self.decl_statement(t)?,
                }
                t = self.yylex()?;
            }
            self.lookup = Lookup::Normal;
            initvarnos = self.add_initdatums();
        }
        if t.tok != Tok::Kw(Kw::BEGIN) {
            return self.syntax_error();
        }
        let begin_loc = t.loc;
        let (body, t) = self.proc_sect()?;
        let (exceptions, t) = if Self::tok_is_keyword(&t.tok, Kw::EXCEPTION) {
            let (e, t) = self.exception_sect(t.loc)?;
            (Some(e), t)
        } else {
            (None, t)
        };
        if t.tok != Tok::Kw(Kw::END) {
            return self.syntax_error();
        }
        let (end_label, end_loc) = self.opt_label()?;
        let lineno = self.sc.lineno(begin_loc);
        self.check_labels(label.as_deref(), end_label.as_deref(), end_loc)?;
        self.ns_pop();
        Ok((
            Block {
                label,
                initvarnos,
                body,
                exceptions,
            },
            lineno,
        ))
    }

    /// exception_sect after K_EXCEPTION: the handlers and the token after
    /// them.
    fn exception_sect(&mut self, loc: usize) -> Result<(ExceptionBlock, TokInfo)> {
        let lineno = self.sc.lineno(loc);
        let coll = self.f.input_collation;
        let text = self.build_datatype(TEXT, -1, coll)?;
        let sqlstate_varno = self.build_variable("sqlstate", lineno, text.clone(), true)?;
        let sqlerrm_varno = self.build_variable("sqlerrm", lineno, text, true)?;
        for d in [sqlstate_varno, sqlerrm_varno] {
            if let Datum::Var(v) = &mut self.datums[d] {
                v.isconst = true;
            }
        }
        let mut exc_list = Vec::new();
        let mut t = self.yylex()?;
        loop {
            if t.tok != Tok::Kw(Kw::WHEN) {
                if exc_list.is_empty() {
                    return self.syntax_error();
                }
                break;
            }
            let wloc = t.loc;
            let mut conditions = Vec::new();
            loop {
                let name = self.any_identifier()?;
                if name != "sqlstate" {
                    conditions.extend(Self::parse_err_condition(&name)?);
                } else {
                    let s = self.yylex()?;
                    let Tok::SConst(code) = &s.tok else {
                        return self.syntax_error();
                    };
                    if !valid_sqlstate(code) {
                        return Err(self.yyerror("invalid SQLSTATE code"));
                    }
                    conditions.push(Condition::State(code.as_bytes().try_into().unwrap()));
                }
                let n = self.yylex()?;
                match n.tok {
                    Tok::Kw(Kw::OR) => continue,
                    Tok::Kw(Kw::THEN) => break,
                    _ => return self.syntax_error(),
                }
            }
            let (action, next) = self.proc_sect()?;
            let lineno = self.sc.lineno(wloc);
            exc_list.push(Exception {
                lineno,
                conditions,
                action,
            });
            t = next;
        }
        Ok((
            ExceptionBlock {
                sqlstate_varno,
                sqlerrm_varno,
                exc_list,
            },
            t,
        ))
    }

    /// stmt_loop, stmt_while, stmt_for, stmt_foreach_a after the label
    /// (pushed as a loop label).
    fn loop_stmt(&mut self, label: Option<String>, t: TokInfo) -> Result<Stmt> {
        let loc = t.loc;
        let kind = match t.tok {
            Tok::Kw(Kw::LOOP) => {
                let (body, end_label, end_loc) = self.loop_body()?;
                self.check_labels(label.as_deref(), end_label.as_deref(), end_loc)?;
                StmtKind::Loop { label, body }
            }
            Tok::Kw(Kw::WHILE) => {
                let cond = self.read_sql_expression(Tok::Kw(Kw::LOOP), "LOOP")?;
                let (body, end_label, end_loc) = self.loop_body()?;
                self.check_labels(label.as_deref(), end_label.as_deref(), end_loc)?;
                StmtKind::While { label, cond, body }
            }
            Tok::Kw(Kw::FOR) => {
                let fv = self.for_variable()?;
                if self.yylex()?.tok != Tok::Kw(Kw::IN) {
                    return self.syntax_error();
                }
                let ctl = self.for_control(fv)?;
                let (body, end_label, end_loc) = self.loop_body()?;
                let kind = match ctl {
                    ForCtl::I {
                        var,
                        lower,
                        upper,
                        step,
                        reverse,
                    } => StmtKind::ForI {
                        label: label.clone(),
                        var,
                        lower,
                        upper,
                        step,
                        reverse,
                        body,
                    },
                    ForCtl::S { var, query } => StmtKind::ForS {
                        label: label.clone(),
                        var,
                        query,
                        body,
                    },
                    ForCtl::C {
                        var,
                        curvar,
                        argquery,
                    } => StmtKind::ForC {
                        label: label.clone(),
                        var,
                        curvar,
                        argquery,
                        body,
                    },
                    ForCtl::Dyn { var, query, params } => StmtKind::DynForS {
                        label: label.clone(),
                        var,
                        query,
                        params,
                        body,
                    },
                };
                self.check_labels(label.as_deref(), end_label.as_deref(), end_loc)?;
                kind
            }
            _ => {
                // FOREACH
                let fv = self.for_variable()?;
                let mut t = self.yylex()?;
                let mut slice = 0;
                if Self::tok_is_keyword(&t.tok, Kw::SLICE) {
                    let n = self.yylex()?;
                    let Tok::IConst(i) = n.tok else {
                        return self.syntax_error();
                    };
                    slice = i;
                    t = self.yylex()?;
                }
                if t.tok != Tok::Kw(Kw::IN) {
                    return self.syntax_error();
                }
                let a = self.yylex()?;
                if !Self::tok_is_keyword(&a.tok, Kw::ARRAY) {
                    return self.syntax_error();
                }
                let expr = self.read_sql_expression(Tok::Kw(Kw::LOOP), "LOOP")?;
                let (body, end_label, end_loc) = self.loop_body()?;
                let varno = match (fv.row, fv.scalar) {
                    (Some(r), _) | (None, Some(r)) => {
                        self.check_assignable(r, fv.loc)?;
                        r
                    }
                    _ => {
                        return Err(self.errpos(
                            error!(
                                sqlstate::SYNTAX_ERROR,
                                "loop variable of FOREACH must be a known variable or list of variables"
                            ),
                            fv.loc,
                        ));
                    }
                };
                self.check_labels(label.as_deref(), end_label.as_deref(), end_loc)?;
                StmtKind::ForeachA {
                    label,
                    varno,
                    slice,
                    expr,
                    body,
                }
            }
        };
        let lineno = self.sc.lineno(loc);
        self.ns_pop();
        Ok(self.mk(lineno, kind))
    }

    /// loop_body: proc_sect K_END K_LOOP opt_label ';'
    fn loop_body(&mut self) -> Result<(Vec<Stmt>, Option<String>, usize)> {
        let (body, t) = self.proc_sect()?;
        if t.tok != Tok::Kw(Kw::END) {
            return self.syntax_error();
        }
        if self.yylex()?.tok != Tok::Kw(Kw::LOOP) {
            return self.syntax_error();
        }
        let (label, loc) = self.opt_label()?;
        self.expect(';')?;
        Ok((body, label, loc))
    }

    /// for_variable
    fn for_variable(&mut self) -> Result<ForVar> {
        let t = self.yylex()?;
        let loc = t.loc;
        match &t.tok {
            Tok::Datum { dno, .. } => {
                let name = Self::name_of_datum(&t.tok);
                let lineno = self.sc.lineno(loc);
                let dno = *dno;
                if self.datums[dno].is_row_or_rec() {
                    return Ok(ForVar {
                        name,
                        lineno,
                        loc,
                        scalar: None,
                        row: Some(dno),
                    });
                }
                let mut fv = ForVar {
                    name,
                    lineno,
                    loc,
                    scalar: Some(dno),
                    row: None,
                };
                if self.peek()? == Tok::Char(',') {
                    fv.row = Some(self.read_into_scalar_list(fv.name.clone(), dno, loc)?);
                }
                Ok(fv)
            }
            Tok::Word { ident, .. } => {
                let lineno = self.sc.lineno(loc);
                if self.peek()? == Tok::Char(',') {
                    return Err(self.word_is_not_variable(ident, loc));
                }
                Ok(ForVar {
                    name: ident.clone(),
                    lineno,
                    loc,
                    scalar: None,
                    row: None,
                })
            }
            Tok::CWord(ids) => Err(self.word_is_not_variable(&ids.join("."), loc)),
            _ => self.syntax_error(),
        }
    }

    /// for_control after `for_variable K_IN`.
    fn for_control(&mut self, fv: ForVar) -> Result<ForCtl> {
        let t = self.yylex()?;
        let tokloc = t.loc;
        if Self::tok_is_keyword(&t.tok, Kw::EXECUTE) {
            let (query, mut term) =
                self.read_sql_expression2(Tok::Kw(Kw::LOOP), Tok::Kw(Kw::USING), "LOOP or USING")?;
            let var = self.query_loop_var(&fv, sqlstate::DATATYPE_MISMATCH)?;
            let mut params = Vec::new();
            if term == Tok::Kw(Kw::USING) {
                loop {
                    let (e, t) =
                        self.read_sql_expression2(Tok::Char(','), Tok::Kw(Kw::LOOP), ", or LOOP")?;
                    params.push(e);
                    term = t;
                    if term != Tok::Char(',') {
                        break;
                    }
                }
            }
            return Ok(ForCtl::Dyn { var, query, params });
        }
        if let Tok::Datum { dno, .. } = &t.tok
            && let Datum::Var(v) = &self.datums[*dno]
            && v.datatype.typoid == REFCURSOR
        {
            let curvar = *dno;
            if fv.scalar.is_some() && fv.row.is_some() {
                return Err(self.errpos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "cursor FOR loop must have only one target variable"
                    ),
                    fv.loc,
                ));
            }
            if v.cursor.is_none() {
                return Err(self.errpos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "cursor FOR loop must use a bound cursor variable"
                    ),
                    tokloc,
                ));
            }
            let argquery = self.read_cursor_args(curvar, Tok::Kw(Kw::LOOP))?;
            let var = self.build_record(&fv.name, fv.lineno, None, RECORD, true);
            return Ok(ForCtl::C {
                var,
                curvar,
                argquery,
            });
        }
        let reverse = Self::tok_is_keyword(&t.tok, Kw::REVERSE);
        if !reverse {
            self.push_back(t);
        }
        let (expr1, expr1loc, term) = self.read_sql_construct(
            &[Tok::DotDot, Tok::Kw(Kw::LOOP)],
            "LOOP",
            RawParseMode::Default,
            true,
            false,
        )?;
        if term.tok == Tok::DotDot {
            self.exprs[expr1].mode = RawParseMode::PlpgsqlExpr;
            self.check_sql_expr(expr1, expr1loc)?;
            let (upper, t) =
                self.read_sql_expression2(Tok::Kw(Kw::LOOP), Tok::Kw(Kw::BY), "LOOP")?;
            let step = if t == Tok::Kw(Kw::BY) {
                Some(self.read_sql_expression(Tok::Kw(Kw::LOOP), "LOOP")?)
            } else {
                None
            };
            if fv.scalar.is_some() && fv.row.is_some() {
                return Err(self.errpos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "integer FOR loop must have only one target variable"
                    ),
                    fv.loc,
                ));
            }
            let dt = self.build_datatype(INT4, -1, 0)?;
            let var = self.build_variable(&fv.name, fv.lineno, dt, true)?;
            return Ok(ForCtl::I {
                var,
                lower: expr1,
                upper,
                step,
                reverse,
            });
        }
        if reverse {
            return Err(self.errpos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "cannot specify REVERSE in query FOR loop"
                ),
                tokloc,
            ));
        }
        self.check_sql_expr(expr1, expr1loc)?;
        let var = self.query_loop_var(&fv, sqlstate::SYNTAX_ERROR)?;
        Ok(ForCtl::S { var, query: expr1 })
    }

    /// The loop variable of a FOR over rows.
    fn query_loop_var(&mut self, fv: &ForVar, code: errors::SqlState) -> Result<Dno> {
        if let Some(r) = fv.row {
            self.check_assignable(r, fv.loc)?;
            return Ok(r);
        }
        if let Some(s) = fv.scalar {
            return self.make_scalar_list1(fv.name.clone(), s, fv.lineno, fv.loc);
        }
        Err(self.errpos(
            PgError::new(
                Severity::Error,
                code,
                "loop variable of loop over rows must be a record variable or list of scalar variables",
                vec![],
            ),
            fv.loc,
        ))
    }

    /// stmt_assign from its T_DATUM.
    fn stmt_assign(&mut self, t: TokInfo) -> Result<Stmt> {
        let Tok::Datum {
            dno, ident, idents, ..
        } = &t.tok
        else {
            unreachable!()
        };
        let mode = match if ident.is_some() { 1 } else { idents.len() } {
            1 => RawParseMode::PlpgsqlAssign1,
            2 => RawParseMode::PlpgsqlAssign2,
            _ => RawParseMode::PlpgsqlAssign3,
        };
        let dno = *dno;
        self.check_assignable(dno, t.loc)?;
        let loc = t.loc;
        self.push_back(t);
        let (expr, _, _) = self.read_sql_construct(&[Tok::Char(';')], ";", mode, false, true)?;
        self.mark_assignment_source(expr, dno);
        let lineno = self.sc.lineno(loc);
        Ok(self.mk(lineno, StmtKind::Assign { varno: dno, expr }))
    }

    /// `check_assignable`.
    fn check_assignable(&self, dno: Dno, loc: usize) -> Result<()> {
        match &self.datums[dno] {
            Datum::Var(Var {
                isconst: true,
                refname,
                ..
            })
            | Datum::Rec(Rec {
                isconst: true,
                refname,
                ..
            }) => Err(self.errpos(
                error!(
                    sqlstate::ERROR_IN_ASSIGNMENT,
                    "variable \"%s\" is declared CONSTANT", refname
                ),
                loc,
            )),
            Datum::RecField(f) => self.check_assignable(f.recparentno, loc),
            _ => Ok(()),
        }
    }

    /// stmt_if after K_IF.
    fn stmt_if(&mut self, loc: usize) -> Result<Stmt> {
        let cond = self.read_sql_expression(Tok::Kw(Kw::THEN), "THEN")?;
        let (then_body, mut t) = self.proc_sect()?;
        let mut elsifs = Vec::new();
        while Self::tok_is_keyword(&t.tok, Kw::ELSIF) {
            let eloc = t.loc;
            let c = self.read_sql_expression(Tok::Kw(Kw::THEN), "THEN")?;
            let (b, n) = self.proc_sect()?;
            let lineno = self.sc.lineno(eloc);
            elsifs.push((lineno, c, b));
            t = n;
        }
        let mut else_body = Vec::new();
        if t.tok == Tok::Kw(Kw::ELSE) {
            let (b, n) = self.proc_sect()?;
            else_body = b;
            t = n;
        }
        if t.tok != Tok::Kw(Kw::END) || self.yylex()?.tok != Tok::Kw(Kw::IF) {
            return self.syntax_error();
        }
        self.expect(';')?;
        let lineno = self.sc.lineno(loc);
        Ok(self.mk(
            lineno,
            StmtKind::If {
                cond,
                then_body,
                elsifs,
                else_body,
            },
        ))
    }

    /// stmt_case after K_CASE (`make_case`).
    fn stmt_case(&mut self, loc: usize) -> Result<Stmt> {
        let t = self.yylex()?;
        let t_expr = if t.tok != Tok::Kw(Kw::WHEN) {
            self.push_back(t);
            Some(self.read_sql_expression(Tok::Kw(Kw::WHEN), "WHEN")?)
        } else {
            None
        };
        let mut whens = Vec::new();
        let mut t = self.last.clone();
        while t.tok == Tok::Kw(Kw::WHEN) {
            let wloc = t.loc;
            let expr = self.read_sql_expression(Tok::Kw(Kw::THEN), "THEN")?;
            let (stmts, n) = self.proc_sect()?;
            let lineno = self.sc.lineno(wloc);
            whens.push(CaseWhen {
                lineno,
                expr,
                stmts,
            });
            t = n;
        }
        if whens.is_empty() {
            return self.syntax_error();
        }
        let mut else_stmts = None;
        if t.tok == Tok::Kw(Kw::ELSE) {
            let (b, n) = self.proc_sect()?;
            else_stmts = Some(b);
            t = n;
        }
        if t.tok != Tok::Kw(Kw::END) || self.yylex()?.tok != Tok::Kw(Kw::CASE) {
            return self.syntax_error();
        }
        self.expect(';')?;
        let lineno = self.sc.lineno(loc);
        let mut t_varno = 0;
        if t_expr.is_some() {
            let varname = format!("__Case__Variable_{}__", self.datums.len());
            let dt = self.build_datatype(INT4, -1, 0)?;
            t_varno = self.build_variable(&varname, lineno, dt, true)?;
            for w in &whens {
                let e = &mut self.exprs[w.expr];
                e.query = format!("\"{varname}\" IN ({})", e.query);
                e.ns = self.ns_top;
            }
        }
        Ok(self.mk(
            lineno,
            StmtKind::Case {
                t_expr,
                t_varno,
                whens,
                else_stmts,
            },
        ))
    }

    /// stmt_exit from EXIT/CONTINUE.
    fn stmt_exit(&mut self, t: TokInfo) -> Result<Stmt> {
        let is_exit = t.tok == Tok::Kw(Kw::EXIT);
        let loc = t.loc;
        let n = self.yylex()?;
        let mut label = None;
        let mut label_loc = 0;
        let n = match &n.tok {
            Tok::Char(';') | Tok::Kw(Kw::WHEN) => n,
            _ => {
                label = Some(self.any_identifier_of(&n)?);
                label_loc = n.loc;
                self.yylex()?
            }
        };
        let cond = match n.tok {
            Tok::Char(';') => None,
            Tok::Kw(Kw::WHEN) => Some(self.read_sql_expression(Tok::Char(';'), ";")?),
            _ => return self.syntax_error(),
        };
        let lineno = self.sc.lineno(loc);
        if let Some(l) = &label {
            let Some(it) = ns_lookup_label(&self.ns, self.ns_top, l) else {
                return Err(self.errpos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "there is no label \"%s\" attached to any block or loop enclosing this statement",
                        l
                    ),
                    label_loc,
                ));
            };
            if it.kind != NsKind::Label(LabelType::Loop) && !is_exit {
                return Err(self.errpos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "block label \"%s\" cannot be used in CONTINUE", l
                    ),
                    label_loc,
                ));
            }
        } else if ns_find_nearest_loop(&self.ns, self.ns_top).is_none() {
            let e = if is_exit {
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "EXIT cannot be used outside a loop, unless it has a label"
                )
            } else {
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "CONTINUE cannot be used outside a loop"
                )
            };
            return Err(self.errpos(e, loc));
        }
        Ok(self.mk(
            lineno,
            StmtKind::Exit {
                is_exit,
                label,
                cond,
            },
        ))
    }

    /// stmt_return after K_RETURN.
    fn stmt_return(&mut self, loc: usize) -> Result<Stmt> {
        let t = self.yylex()?;
        if t.tok == Tok::Eof {
            return Err(self.yyerror("unexpected end of function definition"));
        }
        if Self::tok_is_keyword(&t.tok, Kw::NEXT) {
            if !self.f.retset {
                return Err(self.errpos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "cannot use RETURN NEXT in a non-SETOF function"
                    ),
                    loc,
                ));
            }
            let lineno = self.sc.lineno(loc);
            let (expr, retvarno) = if let Some(o) = self.f.out_param_varno {
                let n = self.yylex()?;
                if n.tok != Tok::Char(';') {
                    return Err(self.errpos(
                        error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "RETURN NEXT cannot have a parameter in function with OUT parameters"
                        ),
                        n.loc,
                    ));
                }
                (None, Some(o))
            } else {
                self.return_value()?
            };
            return Ok(self.mk(lineno, StmtKind::ReturnNext { expr, retvarno }));
        }
        if Self::tok_is_keyword(&t.tok, Kw::QUERY) {
            if !self.f.retset {
                return Err(self.errpos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "cannot use RETURN QUERY in a non-SETOF function"
                    ),
                    loc,
                ));
            }
            let lineno = self.sc.lineno(loc);
            let t = self.yylex()?;
            let (mut query, mut dynquery, mut params) = (None, None, Vec::new());
            if !Self::tok_is_keyword(&t.tok, Kw::EXECUTE) {
                self.push_back(t);
                query = Some(self.read_sql_stmt()?);
            } else {
                let (e, mut term) =
                    self.read_sql_expression2(Tok::Char(';'), Tok::Kw(Kw::USING), "; or USING")?;
                dynquery = Some(e);
                if term == Tok::Kw(Kw::USING) {
                    loop {
                        let (e, t) =
                            self.read_sql_expression2(Tok::Char(','), Tok::Char(';'), ", or ;")?;
                        params.push(e);
                        term = t;
                        if term != Tok::Char(',') {
                            break;
                        }
                    }
                }
            }
            return Ok(self.mk(
                lineno,
                StmtKind::ReturnQuery {
                    query,
                    dynquery,
                    params,
                },
            ));
        }
        self.push_back(t);
        let lineno = self.sc.lineno(loc);
        let (mut expr, mut retvarno) = (None, None);
        if self.f.retset {
            let n = self.yylex()?;
            if n.tok != Tok::Char(';') {
                return Err(self.errpos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "RETURN cannot have a parameter in function returning set"
                    )
                    .hint("Use RETURN NEXT or RETURN QUERY.", vec![]),
                    n.loc,
                ));
            }
        } else if self.f.rettype == crate::VOID {
            let n = self.yylex()?;
            if n.tok != Tok::Char(';') {
                return Err(self.errpos(
                    if self.f.prokind == b'p' {
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "RETURN cannot have a parameter in a procedure"
                        )
                    } else {
                        error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "RETURN cannot have a parameter in function returning void"
                        )
                    },
                    n.loc,
                ));
            }
        } else if let Some(o) = self.f.out_param_varno {
            let n = self.yylex()?;
            if n.tok != Tok::Char(';') {
                return Err(self.errpos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "RETURN cannot have a parameter in function with OUT parameters"
                    ),
                    n.loc,
                ));
            }
            retvarno = Some(o);
        } else {
            (expr, retvarno) = self.return_value()?;
        }
        Ok(self.mk(lineno, StmtKind::Return { expr, retvarno }))
    }

    /// A RETURN [NEXT] value: a plain variable, or an expression.
    fn return_value(&mut self) -> Result<(Option<ExprId>, Option<Dno>)> {
        let t = self.yylex()?;
        if let Tok::Datum { dno, .. } = &t.tok
            && self.peek()? == Tok::Char(';')
            && !matches!(self.datums[*dno], Datum::RecField(_))
        {
            let dno = *dno;
            self.yylex()?;
            return Ok((None, Some(dno)));
        }
        self.push_back(t);
        Ok((Some(self.read_sql_expression(Tok::Char(';'), ";")?), None))
    }

    /// stmt_raise after K_RAISE.
    fn stmt_raise(&mut self, loc: usize) -> Result<Stmt> {
        let lineno = self.sc.lineno(loc);
        let mut level = Severity::Error;
        let (mut condname, mut message, mut params, mut options) =
            (None, None, Vec::new(), Vec::new());
        let mut t = self.yylex()?;
        if t.tok == Tok::Eof {
            return Err(self.yyerror("unexpected end of function definition"));
        }
        if t.tok != Tok::Char(';') {
            let levels = [
                (Kw::EXCEPTION, Severity::Error),
                (Kw::WARNING, Severity::Warning),
                (Kw::NOTICE, Severity::Notice),
                (Kw::INFO, Severity::Info),
                (Kw::LOG, Severity::Log),
                (Kw::DEBUG, Severity::Debug1),
            ];
            if let Some((_, l)) = levels
                .iter()
                .find(|(k, _)| Self::tok_is_keyword(&t.tok, *k))
            {
                level = *l;
                t = self.yylex()?;
            }
            if t.tok == Tok::Eof {
                return Err(self.yyerror("unexpected end of function definition"));
            }
            if let Tok::SConst(m) = &t.tok {
                message = Some(m.clone());
                t = self.yylex()?;
                if !matches!(t.tok, Tok::Char(',' | ';') | Tok::Kw(Kw::USING)) {
                    return self.syntax_error();
                }
                while t.tok == Tok::Char(',') {
                    let (e, _, term) = self.read_sql_construct(
                        &[Tok::Char(','), Tok::Char(';'), Tok::Kw(Kw::USING)],
                        ", or ; or USING",
                        RawParseMode::PlpgsqlExpr,
                        true,
                        true,
                    )?;
                    params.push(e);
                    t = term;
                }
            } else if t.tok != Tok::Kw(Kw::USING) {
                if Self::tok_is_keyword(&t.tok, Kw::SQLSTATE) {
                    let s = self.yylex()?;
                    let Tok::SConst(code) = &s.tok else {
                        return self.syntax_error();
                    };
                    if !valid_sqlstate(code) {
                        return Err(self.yyerror("invalid SQLSTATE code"));
                    }
                    condname = Some(code.clone());
                } else {
                    let name = match &t.tok {
                        Tok::Word { ident, .. } => ident.clone(),
                        tok if tok.unreserved_kw().is_some() => {
                            tok.unreserved_kw().unwrap().text().to_string()
                        }
                        _ => return self.syntax_error(),
                    };
                    Self::recognize_err_condition(&name, false)?;
                    condname = Some(name);
                }
                t = self.yylex()?;
                if !matches!(t.tok, Tok::Char(';') | Tok::Kw(Kw::USING)) {
                    return self.syntax_error();
                }
            }
            if t.tok == Tok::Kw(Kw::USING) {
                options = self.read_raise_options()?;
            }
        }
        // check_raise_parameters
        if let Some(m) = &message {
            let mut expected = 0;
            let b = m.as_bytes();
            let mut i = 0;
            while i < b.len() {
                if b[i] == b'%' {
                    if b.get(i + 1) == Some(&b'%') {
                        i += 1;
                    } else {
                        expected += 1;
                    }
                }
                i += 1;
            }
            if expected < params.len() {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "too many parameters specified for RAISE"
                ));
            }
            if expected > params.len() {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "too few parameters specified for RAISE"
                ));
            }
        }
        Ok(self.mk(
            lineno,
            StmtKind::Raise {
                level,
                condname,
                message,
                params,
                options,
            },
        ))
    }

    /// `read_raise_options`, after USING.
    fn read_raise_options(&mut self) -> Result<Vec<(RaiseOpt, ExprId)>> {
        let mut v = Vec::new();
        loop {
            let t = self.yylex()?;
            if t.tok == Tok::Eof {
                return Err(self.yyerror("unexpected end of function definition"));
            }
            let opts = [
                (Kw::ERRCODE, RaiseOpt::Errcode),
                (Kw::MESSAGE, RaiseOpt::Message),
                (Kw::DETAIL, RaiseOpt::Detail),
                (Kw::HINT, RaiseOpt::Hint),
                (Kw::COLUMN, RaiseOpt::Column),
                (Kw::CONSTRAINT, RaiseOpt::Constraint),
                (Kw::DATATYPE, RaiseOpt::Datatype),
                (Kw::TABLE, RaiseOpt::Table),
                (Kw::SCHEMA, RaiseOpt::Schema),
            ];
            let Some((_, o)) = opts.iter().find(|(k, _)| Self::tok_is_keyword(&t.tok, *k)) else {
                return Err(self.yyerror("unrecognized RAISE statement option"));
            };
            let e = self.yylex()?;
            if !matches!(e.tok, Tok::Char('=') | Tok::ColonEquals) {
                return Err(self.yyerror("syntax error, expected \"=\""));
            }
            let (expr, term) =
                self.read_sql_expression2(Tok::Char(','), Tok::Char(';'), ", or ;")?;
            v.push((*o, expr));
            if term == Tok::Char(';') {
                return Ok(v);
            }
        }
    }

    /// stmt_assert after K_ASSERT.
    fn stmt_assert(&mut self, loc: usize) -> Result<Stmt> {
        let lineno = self.sc.lineno(loc);
        let (cond, t) = self.read_sql_expression2(Tok::Char(','), Tok::Char(';'), ", or ;")?;
        let message = if t == Tok::Char(',') {
            Some(self.read_sql_expression(Tok::Char(';'), ";")?)
        } else {
            None
        };
        Ok(self.mk(lineno, StmtKind::Assert { cond, message }))
    }

    /// stmt_perform from K_PERFORM: the statement with SELECT for PERFORM.
    fn stmt_perform(&mut self, t: TokInfo) -> Result<Stmt> {
        let loc = t.loc;
        let lineno = self.sc.lineno(loc);
        self.push_back(t);
        let (expr, startloc, _) =
            self.read_sql_construct(&[Tok::Char(';')], ";", RawParseMode::Default, false, false)?;
        // " SELECT" over "perform", then drop the leading space.
        let q = &mut self.exprs[expr].query;
        *q = format!("SELECT{}", &q[7.min(q.len())..]);
        self.check_sql_expr(expr, startloc + 1)?;
        Ok(self.mk(lineno, StmtKind::Perform { expr }))
    }

    /// `make_execsql_stmt`: a SQL statement from its first token, with
    /// any INTO target taken out (replaced by spaces).
    fn make_execsql_stmt(&mut self, first: Tok, location: usize) -> Result<Stmt> {
        let save = self.lookup;
        self.lookup = Lookup::Expr;
        let mut tokens = [0u8; 4];
        let mut token_count = 0usize;
        if matches!(&first, Tok::Word { ident, .. } if ident == "create") {
            tokens[0] = b'c';
        }
        token_count += 1;
        let (mut have_into, mut have_strict) = (false, false);
        let (mut into_start, mut into_end) = (None, None::<usize>);
        let mut target = None;
        let (mut paren_depth, mut begin_depth) = (0, 0);
        let mut in_routine = false;
        let mut tok = first.clone();
        let end;
        loop {
            let prev = tok;
            let t = self.yylex()?;
            tok = t.tok.clone();
            if have_into && into_end.is_none() {
                into_end = Some(t.loc);
            }
            if tokens[0] == b'c' && token_count < tokens.len() {
                tokens[token_count] = match &tok {
                    Tok::Kw(Kw::OR) => b'o',
                    Tok::Word { ident, .. } if ident == "replace" => b'r',
                    Tok::Word { ident, .. } if ident == "function" || ident == "procedure" => b'f',
                    _ => 0,
                };
                if tokens[1] == b'f'
                    || (tokens[1] == b'o' && tokens[2] == b'r' && tokens[3] == b'f')
                {
                    in_routine = true;
                }
                token_count += 1;
            }
            match tok {
                Tok::Char('(') => paren_depth += 1,
                Tok::Char(')') if paren_depth > 0 => paren_depth -= 1,
                _ => {}
            }
            if in_routine && paren_depth == 0 {
                match tok {
                    Tok::Kw(Kw::BEGIN | Kw::CASE) => begin_depth += 1,
                    Tok::Kw(Kw::END) if begin_depth > 0 => begin_depth -= 1,
                    _ => {}
                }
            }
            if tok == Tok::Char(';') && paren_depth == 0 && begin_depth == 0 {
                end = t.loc;
                break;
            }
            if tok == Tok::Eof {
                self.lookup = save;
                return Err(self.yyerror("unexpected end of function definition"));
            }
            if tok == Tok::Kw(Kw::INTO) {
                if matches!(prev, Tok::Kw(Kw::INSERT | Kw::MERGE)) || first == Tok::Kw(Kw::IMPORT) {
                    continue;
                }
                if have_into {
                    self.lookup = save;
                    return Err(self.yyerror("INTO specified more than once"));
                }
                have_into = true;
                into_start = Some(t.loc);
                self.lookup = Lookup::Normal;
                let (tg, strict) = self.read_into_target(true)?;
                target = Some(tg);
                have_strict = strict;
                self.lookup = Lookup::Expr;
            }
        }
        self.lookup = save;
        let src = self.src();
        let mut q = match (into_start, into_end) {
            (Some(s), Some(e)) => {
                format!("{}{}{}", &src[location..s], " ".repeat(e - s), &src[e..end])
            }
            _ => src[location..end].to_string(),
        };
        while q.ends_with([' ', '\t', '\n', '\r', '\x0b', '\x0c']) {
            q.pop();
        }
        let expr = self.make_expr(q, RawParseMode::Default);
        self.check_sql_expr(expr, location)?;
        let lineno = self.sc.lineno(location);
        Ok(self.mk(
            lineno,
            StmtKind::ExecSql {
                sqlstmt: expr,
                into: have_into,
                strict: have_strict,
                target,
            },
        ))
    }

    /// `read_into_target`, after INTO: the target and STRICT.
    fn read_into_target(&mut self, strict_ok: bool) -> Result<(Dno, bool)> {
        let mut t = self.yylex()?;
        let mut strict = false;
        if strict_ok && Self::tok_is_keyword(&t.tok, Kw::STRICT) {
            strict = true;
            t = self.yylex()?;
        }
        let Tok::Datum { dno, .. } = &t.tok else {
            return Err(self.current_token_is_not_variable(&t));
        };
        let dno = *dno;
        if self.datums[dno].is_row_or_rec() {
            self.check_assignable(dno, t.loc)?;
            let n = self.yylex()?;
            if n.tok == Tok::Char(',') {
                return Err(self.errpos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "record variable cannot be part of multiple-item INTO list"
                    ),
                    n.loc,
                ));
            }
            self.push_back(n);
            return Ok((dno, strict));
        }
        let name = Self::name_of_datum(&t.tok);
        Ok((self.read_into_scalar_list(name, dno, t.loc)?, strict))
    }

    /// `read_into_scalar_list`.
    fn read_into_scalar_list(&mut self, name: String, dno: Dno, loc: usize) -> Result<Dno> {
        self.check_assignable(dno, loc)?;
        let (mut names, mut varnos) = (vec![name], vec![dno]);
        let mut t = self.yylex()?;
        while t.tok == Tok::Char(',') {
            if names.len() >= 1024 {
                return Err(self.errpos(
                    error!(
                        sqlstate::PROGRAM_LIMIT_EXCEEDED,
                        "too many INTO variables specified"
                    ),
                    t.loc,
                ));
            }
            let v = self.yylex()?;
            let Tok::Datum { dno, .. } = &v.tok else {
                return Err(self.current_token_is_not_variable(&v));
            };
            let dno = *dno;
            self.check_assignable(dno, v.loc)?;
            if self.datums[dno].is_row_or_rec() {
                return Err(self.errpos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "\"%s\" is not a scalar variable",
                        Self::name_of_datum(&v.tok)
                    ),
                    v.loc,
                ));
            }
            names.push(Self::name_of_datum(&v.tok));
            varnos.push(dno);
            t = self.yylex()?;
        }
        self.push_back(t);
        let lineno = self.sc.lineno(loc);
        Ok(self.adddatum(Datum::Row(Row {
            refname: "(unnamed row)".into(),
            lineno,
            fieldnames: names,
            varnos,
        })))
    }

    /// `make_scalar_list1`.
    fn make_scalar_list1(
        &mut self,
        name: String,
        dno: Dno,
        lineno: i32,
        loc: usize,
    ) -> Result<Dno> {
        self.check_assignable(dno, loc)?;
        Ok(self.adddatum(Datum::Row(Row {
            refname: "(unnamed row)".into(),
            lineno,
            fieldnames: vec![name],
            varnos: vec![dno],
        })))
    }

    /// stmt_dynexecute after K_EXECUTE.
    fn stmt_dynexecute(&mut self, loc: usize) -> Result<Stmt> {
        let (query, _, mut end) = self.read_sql_construct(
            &[Tok::Kw(Kw::INTO), Tok::Kw(Kw::USING), Tok::Char(';')],
            "INTO or USING or ;",
            RawParseMode::PlpgsqlExpr,
            true,
            true,
        )?;
        let lineno = self.sc.lineno(loc);
        let (mut into, mut strict, mut target, mut params) = (false, false, None, Vec::new());
        loop {
            match end.tok {
                Tok::Kw(Kw::INTO) => {
                    if into {
                        return self.syntax_error();
                    }
                    into = true;
                    let (t, s) = self.read_into_target(true)?;
                    target = Some(t);
                    strict = s;
                    end = self.yylex()?;
                }
                Tok::Kw(Kw::USING) => {
                    if !params.is_empty() {
                        return self.syntax_error();
                    }
                    loop {
                        let (e, _, t) = self.read_sql_construct(
                            &[Tok::Char(','), Tok::Char(';'), Tok::Kw(Kw::INTO)],
                            ", or ; or INTO",
                            RawParseMode::PlpgsqlExpr,
                            true,
                            true,
                        )?;
                        params.push(e);
                        end = t;
                        if end.tok != Tok::Char(',') {
                            break;
                        }
                    }
                }
                Tok::Char(';') => break,
                _ => return self.syntax_error(),
            }
        }
        Ok(self.mk(
            lineno,
            StmtKind::DynExecute {
                query,
                into,
                strict,
                target,
                params,
            },
        ))
    }

    /// cursor_variable
    fn cursor_variable(&mut self) -> Result<Dno> {
        let t = self.yylex()?;
        match &t.tok {
            Tok::Datum { dno, .. } => {
                let dno = *dno;
                let Datum::Var(v) = &self.datums[dno] else {
                    return Err(self.errpos(
                        error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "cursor variable must be a simple variable"
                        ),
                        t.loc,
                    ));
                };
                let refname = v.refname.clone();
                let typoid = v.datatype.typoid;
                if self.peek()? == Tok::Char('[') {
                    return Err(self.errpos(
                        error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "cursor variable must be a simple variable"
                        ),
                        t.loc,
                    ));
                }
                if typoid != REFCURSOR {
                    return Err(self.errpos(
                        error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "variable \"%s\" must be of type cursor or refcursor", refname
                        ),
                        t.loc,
                    ));
                }
                Ok(dno)
            }
            Tok::Word { .. } | Tok::CWord(_) => Err(self.current_token_is_not_variable(&t)),
            _ => self.syntax_error(),
        }
    }

    /// stmt_open after K_OPEN.
    fn stmt_open(&mut self, loc: usize) -> Result<Stmt> {
        let curvar = self.cursor_variable()?;
        let lineno = self.sc.lineno(loc);
        let mut options = CURSOR_OPT_FAST_PLAN;
        let (mut argquery, mut query, mut dynquery, mut params) = (None, None, None, Vec::new());
        let has_query = matches!(&self.datums[curvar], Datum::Var(v) if v.cursor.is_some());
        if !has_query {
            let mut t = self.yylex()?;
            if Self::tok_is_keyword(&t.tok, Kw::NO) {
                t = self.yylex()?;
                if Self::tok_is_keyword(&t.tok, Kw::SCROLL) {
                    options |= CURSOR_OPT_NO_SCROLL;
                    t = self.yylex()?;
                }
            } else if Self::tok_is_keyword(&t.tok, Kw::SCROLL) {
                options |= CURSOR_OPT_SCROLL;
                t = self.yylex()?;
            }
            if t.tok != Tok::Kw(Kw::FOR) {
                return Err(self.yyerror("syntax error, expected \"FOR\""));
            }
            let t = self.yylex()?;
            if Self::tok_is_keyword(&t.tok, Kw::EXECUTE) {
                let (e, mut term) =
                    self.read_sql_expression2(Tok::Kw(Kw::USING), Tok::Char(';'), "USING or ;")?;
                dynquery = Some(e);
                if term == Tok::Kw(Kw::USING) {
                    loop {
                        let (e, t) =
                            self.read_sql_expression2(Tok::Char(','), Tok::Char(';'), ", or ;")?;
                        params.push(e);
                        term = t;
                        if term != Tok::Char(',') {
                            break;
                        }
                    }
                }
            } else {
                self.push_back(t);
                query = Some(self.read_sql_stmt()?);
            }
        } else {
            argquery = self.read_cursor_args(curvar, Tok::Char(';'))?;
        }
        Ok(self.mk(
            lineno,
            StmtKind::Open {
                curvar,
                options,
                argquery,
                query,
                dynquery,
                params,
            },
        ))
    }

    /// `read_cursor_args`, then the `until` token.
    fn read_cursor_args(&mut self, curvar: Dno, until: Tok) -> Result<Option<ExprId>> {
        let Datum::Var(v) = &self.datums[curvar] else {
            unreachable!()
        };
        let refname = v.refname.clone();
        let argrow = v.cursor.as_ref().and_then(|c| c.argrow);
        let t = self.yylex()?;
        let Some(argrow) = argrow else {
            if t.tok == Tok::Char('(') {
                return Err(self.errpos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "cursor \"%s\" has no arguments", refname
                    ),
                    t.loc,
                ));
            }
            if t.tok != until {
                return self.syntax_error();
            }
            return Ok(None);
        };
        if t.tok != Tok::Char('(') {
            return Err(self.errpos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "cursor \"%s\" has arguments", refname
                ),
                t.loc,
            ));
        }
        let Datum::Row(row) = &self.datums[argrow] else {
            unreachable!()
        };
        let fieldnames = row.fieldnames.clone();
        let n = fieldnames.len();
        let mut argv: Vec<Option<String>> = vec![None; n];
        let mut any_named = false;
        for argc in 0..n {
            let t1 = self.sc.internal()?;
            let t2 = self.sc.internal()?;
            let arglocation = t1.loc;
            let named = matches!(t1.tok, Tok::Ident(_))
                && matches!(t2.tok, Tok::ColonEquals | Tok::EqualsGreater);
            self.sc.push_back(t2);
            self.sc.push_back(t1);
            let argpos = if named {
                let save = self.lookup;
                self.lookup = Lookup::Declare;
                let nt = self.yylex()?;
                self.lookup = save;
                let argname = match &nt.tok {
                    Tok::Word { ident, .. } => ident.clone(),
                    Tok::Datum { ident: Some(i), .. } => i.clone(),
                    tok => tok
                        .unreserved_kw()
                        .map_or(String::new(), |k| k.text().into()),
                };
                let Some(p) = fieldnames.iter().position(|f| *f == argname) else {
                    return Err(self.errpos(
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "cursor \"%s\" has no argument named \"%s\"", refname, argname
                        ),
                        nt.loc,
                    ));
                };
                let a = self.yylex()?;
                if !matches!(a.tok, Tok::ColonEquals | Tok::EqualsGreater) {
                    return self.syntax_error();
                }
                any_named = true;
                p
            } else {
                argc
            };
            if argv[argpos].is_some() {
                return Err(self.errpos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "value for parameter \"%s\" of cursor \"%s\" specified more than once",
                        &fieldnames[argpos],
                        refname
                    ),
                    arglocation,
                ));
            }
            let (item, _, end) = self.read_sql_construct(
                &[Tok::Char(','), Tok::Char(')')],
                ",\" or \")",
                RawParseMode::PlpgsqlExpr,
                true,
                true,
            )?;
            argv[argpos] = Some(self.exprs[item].query.clone());
            if end.tok == Tok::Char(')') && argc != n - 1 {
                return Err(self.errpos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "not enough arguments for cursor \"%s\"", refname
                    ),
                    end.loc,
                ));
            }
            if end.tok == Tok::Char(',') && argc == n - 1 {
                return Err(self.errpos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "too many arguments for cursor \"%s\"", refname
                    ),
                    end.loc,
                ));
            }
        }
        let mut ds = String::new();
        for (i, a) in argv.iter().enumerate() {
            ds.push_str(a.as_deref().unwrap_or(""));
            if any_named {
                ds.push_str(" AS ");
                ds.push_str(&quote_identifier(&fieldnames[i]));
            }
            if i < n - 1 {
                ds.push_str(", ");
            }
        }
        let e = self.make_expr(ds, RawParseMode::PlpgsqlExpr);
        let t = self.yylex()?;
        if t.tok != until {
            return self.syntax_error();
        }
        Ok(Some(e))
    }

    /// stmt_fetch / stmt_move from FETCH or MOVE.
    fn stmt_fetch(&mut self, t: TokInfo) -> Result<Stmt> {
        let is_move = t.tok == Tok::Kw(Kw::MOVE);
        let loc = t.loc;
        let mut f = self.read_fetch_direction()?;
        let curvar = self.cursor_variable()?;
        f.curvar = curvar;
        f.is_move = is_move;
        if is_move {
            self.expect(';')?;
        } else {
            let i = self.yylex()?;
            if i.tok != Tok::Kw(Kw::INTO) {
                return self.syntax_error();
            }
            let (target, _) = self.read_into_target(false)?;
            if self.yylex()?.tok != Tok::Char(';') {
                return self.syntax_error();
            }
            if f.returns_multiple_rows {
                return Err(self.errpos(
                    error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "FETCH statement cannot return multiple rows"
                    ),
                    loc,
                ));
            }
            f.target = Some(target);
        }
        let lineno = self.sc.lineno(loc);
        Ok(self.mk(lineno, StmtKind::Fetch(f)))
    }

    /// `read_fetch_direction`.
    fn read_fetch_direction(&mut self) -> Result<Fetch> {
        let mut f = Fetch {
            target: None,
            curvar: 0,
            direction: FetchDir::Forward,
            how_many: 1,
            expr: None,
            is_move: false,
            returns_multiple_rows: false,
        };
        let mut check_from = true;
        let t = self.yylex()?;
        if t.tok == Tok::Eof {
            return Err(self.yyerror("unexpected end of function definition"));
        }
        let kw = |k| Self::tok_is_keyword(&t.tok, k);
        if kw(Kw::NEXT) {
        } else if kw(Kw::PRIOR) {
            f.direction = FetchDir::Backward;
        } else if kw(Kw::FIRST) {
            f.direction = FetchDir::Absolute;
        } else if kw(Kw::LAST) {
            f.direction = FetchDir::Absolute;
            f.how_many = -1;
        } else if kw(Kw::ABSOLUTE) || kw(Kw::RELATIVE) {
            f.direction = if kw(Kw::ABSOLUTE) {
                FetchDir::Absolute
            } else {
                FetchDir::Relative
            };
            f.expr = Some(
                self.read_sql_expression2(Tok::Kw(Kw::FROM), Tok::Kw(Kw::IN), "FROM or IN")?
                    .0,
            );
            check_from = false;
        } else if t.tok == Tok::Kw(Kw::ALL) {
            f.how_many = FETCH_ALL;
            f.returns_multiple_rows = true;
        } else if kw(Kw::FORWARD) || kw(Kw::BACKWARD) {
            if kw(Kw::BACKWARD) {
                f.direction = FetchDir::Backward;
            }
            let n = self.yylex()?;
            if n.tok == Tok::Eof {
                return Err(self.yyerror("unexpected end of function definition"));
            }
            if matches!(n.tok, Tok::Kw(Kw::FROM | Kw::IN)) {
                check_from = false;
            } else if n.tok == Tok::Kw(Kw::ALL) {
                f.how_many = FETCH_ALL;
                f.returns_multiple_rows = true;
            } else {
                self.push_back(n);
                f.expr = Some(
                    self.read_sql_expression2(Tok::Kw(Kw::FROM), Tok::Kw(Kw::IN), "FROM or IN")?
                        .0,
                );
                f.returns_multiple_rows = true;
                check_from = false;
            }
        } else if matches!(t.tok, Tok::Kw(Kw::FROM | Kw::IN)) {
            check_from = false;
        } else if matches!(t.tok, Tok::Datum { .. }) {
            self.push_back(t);
            check_from = false;
        } else {
            self.push_back(t);
            f.expr = Some(
                self.read_sql_expression2(Tok::Kw(Kw::FROM), Tok::Kw(Kw::IN), "FROM or IN")?
                    .0,
            );
            f.returns_multiple_rows = true;
            check_from = false;
        }
        if check_from {
            let n = self.yylex()?;
            if !matches!(n.tok, Tok::Kw(Kw::FROM | Kw::IN)) {
                return Err(self.yyerror("expected FROM or IN"));
            }
        }
        Ok(f)
    }

    /// stmt_getdiag after K_GET.
    fn stmt_getdiag(&mut self, loc: usize) -> Result<Stmt> {
        let mut t = self.yylex()?;
        let mut is_stacked = false;
        if Self::tok_is_keyword(&t.tok, Kw::CURRENT) {
            t = self.yylex()?;
        } else if Self::tok_is_keyword(&t.tok, Kw::STACKED) {
            is_stacked = true;
            t = self.yylex()?;
        }
        if !Self::tok_is_keyword(&t.tok, Kw::DIAGNOSTICS) {
            return self.syntax_error();
        }
        let mut items = Vec::new();
        loop {
            let tg = self.yylex()?;
            let target = match &tg.tok {
                Tok::Datum { dno, .. } => {
                    let dno = *dno;
                    if self.datums[dno].is_row_or_rec() || self.peek()? == Tok::Char('[') {
                        return Err(self.errpos(
                            error!(
                                sqlstate::SYNTAX_ERROR,
                                "\"%s\" is not a scalar variable",
                                Self::name_of_datum(&tg.tok)
                            ),
                            tg.loc,
                        ));
                    }
                    self.check_assignable(dno, tg.loc)?;
                    dno
                }
                Tok::Word { .. } | Tok::CWord(_) => {
                    return Err(self.current_token_is_not_variable(&tg));
                }
                _ => return self.syntax_error(),
            };
            let a = self.yylex()?;
            if !matches!(a.tok, Tok::Char('=') | Tok::ColonEquals) {
                return self.syntax_error();
            }
            let it = self.yylex()?;
            let kinds = [
                (Kw::ROW_COUNT, DiagKind::RowCount),
                (Kw::PG_ROUTINE_OID, DiagKind::RoutineOid),
                (Kw::PG_CONTEXT, DiagKind::Context),
                (Kw::PG_EXCEPTION_DETAIL, DiagKind::ErrorDetail),
                (Kw::PG_EXCEPTION_HINT, DiagKind::ErrorHint),
                (Kw::PG_EXCEPTION_CONTEXT, DiagKind::ErrorContext),
                (Kw::COLUMN_NAME, DiagKind::ColumnName),
                (Kw::CONSTRAINT_NAME, DiagKind::ConstraintName),
                (Kw::PG_DATATYPE_NAME, DiagKind::DatatypeName),
                (Kw::MESSAGE_TEXT, DiagKind::MessageText),
                (Kw::TABLE_NAME, DiagKind::TableName),
                (Kw::SCHEMA_NAME, DiagKind::SchemaName),
                (Kw::RETURNED_SQLSTATE, DiagKind::ReturnedSqlstate),
            ];
            let Some((_, k)) = kinds
                .iter()
                .find(|(k, _)| Self::tok_is_keyword(&it.tok, *k))
            else {
                return Err(self.yyerror("unrecognized GET DIAGNOSTICS item"));
            };
            items.push((target, *k));
            let n = self.yylex()?;
            match n.tok {
                Tok::Char(',') => continue,
                Tok::Char(';') => break,
                _ => return self.syntax_error(),
            }
        }
        let lineno = self.sc.lineno(loc);
        for (_, k) in &items {
            let bad = match k {
                DiagKind::RowCount | DiagKind::RoutineOid => is_stacked,
                DiagKind::Context => false,
                _ => !is_stacked,
            };
            if bad {
                let e = if is_stacked {
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "diagnostics item %s is not allowed in GET STACKED DIAGNOSTICS",
                        k.name()
                    )
                } else {
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "diagnostics item %s is not allowed in GET CURRENT DIAGNOSTICS",
                        k.name()
                    )
                };
                return Err(self.errpos(e, loc));
            }
        }
        Ok(self.mk(lineno, StmtKind::GetDiag { is_stacked, items }))
    }
}

/// How a FOR loop runs.
enum ForCtl {
    I {
        var: Dno,
        lower: ExprId,
        upper: ExprId,
        step: Option<ExprId>,
        reverse: bool,
    },
    S {
        var: Dno,
        query: ExprId,
    },
    C {
        var: Dno,
        curvar: Dno,
        argquery: Option<ExprId>,
    },
    Dyn {
        var: Dno,
        query: ExprId,
        params: Vec<ExprId>,
    },
}

/// Five characters from `[0-9A-Z]`.
pub fn valid_sqlstate(s: &str) -> bool {
    s.len() == 5
        && s.bytes()
            .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase())
}

/// `quote_identifier`.
pub fn quote_identifier(s: &str) -> String {
    String::from_utf8_lossy(&types::quote_identifier(s.as_bytes())).into_owned()
}
