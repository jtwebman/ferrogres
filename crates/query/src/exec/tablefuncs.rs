//! contrib/tablefunc/tablefunc.c: `normal_rand`, `crosstab` (both forms)
//! and `connectby`. The rows are built eagerly (upstream returns a
//! tuplestore too); values go through text like `SPI_getvalue` and
//! `BuildTupleFromCStrings`.

use super::expr::Row;
use super::funcs::{FnCx, Native, Rows, prng};
use crate::spi::{Spi, SpiColumn, SpiKind, SpiResult};
use errors::{Result, args, error, sqlstate};
use parser::RawParseMode;
use std::collections::HashMap;
use storage::Oid;
use types::Datum;
use types::typoid::{INT4, TEXT};

type Strs = Vec<Option<String>>;

fn rows(v: Vec<Row>) -> Result<Rows> {
    Ok(Box::new(v.into_iter().map(Ok)))
}

fn arg(a: &[Option<Datum>], i: usize) -> String {
    String::from_utf8_lossy(a[i].as_ref().map_or(&[][..], |d| d.as_bytes())).into_owned()
}

fn fmt(cx: &FnCx, t: Oid, typmod: i32) -> String {
    let acx = crate::analyze::Cx {
        cat: cx.io.cat,
        sp: cx.io.sp,
        sql: "",
        dt: cx.io.dt,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    crate::analyze::format_type_with_typemod(&acx, t, typmod)
}

fn spi<'a>(cx: &FnCx<'_, 'a>) -> Result<Spi<'a>> {
    Spi::from_io(cx.io).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "function needs a session but has none"
        )
    })
}

/// `SPI_execute(sql, true, 0)`
fn exec(spi: &Spi, sql: &str) -> Result<SpiResult> {
    let plan = spi.prepare(sql, RawParseMode::Default, None)?;
    spi.execute(&plan, &[], 0)
}

/// `SPI_getvalue`
fn getvalue(cx: &FnCx, spi: &Spi, r: &SpiResult, row: &Row, i: usize) -> Result<Option<String>> {
    row[i]
        .as_ref()
        .map(|d| spi.output(cx.io.cat, r.columns[i].typ, d))
        .transpose()
}

/// `get_call_result_type`: the declared result columns (type, typmod).
fn result_desc(cx: &FnCx) -> Result<Vec<(Oid, i32)>> {
    if !cx.coldefs.is_empty() {
        return Ok(cx.coldefs.iter().map(|c| (c.1, c.2)).collect());
    }
    let cat = cx.io.cat;
    if let Some(cols) = cat
        .proc(cx.funcid)
        .and_then(|p| super::sqlfunc::result_columns(cat, p, cx.rettype))
    {
        return Ok(cols.into_iter().flatten().collect());
    }
    if cx.rettype == catalog::pseudo::RECORD {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "function returning record called in context that cannot accept type record"
        ));
    }
    Err(error!(
        sqlstate::DATATYPE_MISMATCH,
        "return type must be a row type"
    ))
}

/// Build the output row from text values (`BuildTupleFromCStrings`).
fn build(cx: &FnCx, spi: &Spi, desc: &[(Oid, i32)], vals: &Strs) -> Result<Row> {
    desc.iter()
        .zip(vals)
        .map(|(&(t, m), v)| {
            v.as_ref()
                .map(|s| spi.input(cx.io.cat, t, s, m))
                .transpose()
        })
        .collect()
}

fn mismatch(msg: &'static str) -> errors::PgError {
    error!(sqlstate::DATATYPE_MISMATCH, "%s", msg)
}

// ---- normal_rand ----

fn normal_rand(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let n = a[0].as_ref().unwrap().as_i32();
    if n < 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "number of rows cannot be negative"
        ));
    }
    let mean = a[1].as_ref().unwrap().as_f64();
    let stddev = a[2].as_ref().unwrap().as_f64();
    let mut out = Vec::with_capacity(n as usize);
    while out.len() < n as usize {
        // get_normal_pair: Knuth's Algorithm P
        let (x1, x2) = prng(cx, |p| {
            loop {
                let v1 = 2.0 * p.double() - 1.0;
                let v2 = 2.0 * p.double() - 1.0;
                let s = v1 * v1 + v2 * v2;
                if s >= 1.0 {
                    continue;
                }
                if s == 0.0 {
                    break (0.0, 0.0);
                }
                let s = ((-2.0 * s.ln()) / s).sqrt();
                break (v1 * s, v2 * s);
            }
        })?;
        out.push(vec![Some(Datum::from_f64(mean + stddev * x1))]);
        if out.len() < n as usize {
            out.push(vec![Some(Datum::from_f64(mean + stddev * x2))]);
        }
    }
    rows(out)
}

// ---- crosstab ----

/// The typmod check shared by compatCrosstabTupleDescs and
/// compatConnectbyTupleDescs.
fn typ_differs(ret: (Oid, i32), sql: &SpiColumn) -> bool {
    ret.0 != sql.typ || (ret.1 >= 0 && ret.1 != sql.typmod)
}

/// compatCrosstabTupleDescs
fn compat_crosstab(cx: &FnCx, ret: &[(Oid, i32)], sql: &[SpiColumn]) -> Result<()> {
    let bad = || mismatch("invalid crosstab return type");
    if ret.len() < 2 {
        return Err(bad().detail("Return row must have at least two columns.", vec![]));
    }
    if typ_differs(ret[0], &sql[0]) {
        return Err(bad().detail(
            "Source row_name datatype %s does not match return row_name datatype %s.",
            args![
                fmt(cx, sql[0].typ, sql[0].typmod),
                fmt(cx, ret[0].0, ret[0].1)
            ],
        ));
    }
    for (i, &r) in ret.iter().enumerate().skip(1) {
        if typ_differs(r, &sql[2]) {
            return Err(bad().detail(
                "Source value datatype %s does not match return value datatype %s in column %d.",
                args![
                    fmt(cx, sql[2].typ, sql[2].typmod),
                    fmt(cx, r.0, r.1),
                    (i + 1) as i32
                ],
            ));
        }
    }
    Ok(())
}

fn crosstab(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let spi = spi(cx)?;
    let r = exec(&spi, &arg(a, 0))?;
    if r.kind != SpiKind::Select || r.rows.is_empty() {
        return rows(vec![]);
    }
    if r.columns.len() != 3 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid crosstab source data query"
        )
        .detail(
            "The query must return 3 columns: row_name, category, and value.",
            vec![],
        ));
    }
    let ret = result_desc(cx)?;
    compat_crosstab(cx, &ret, &r.columns)?;
    let ncat = ret.len() - 1;
    let max = r.rows.len() as i64;
    let mut out = Vec::new();
    let mut call: i64 = 0;
    let mut first = true;
    let mut last: Option<String> = None;
    while call < max {
        let mut skip = false;
        let mut values: Strs = vec![None; ncat + 1];
        for i in 0..ncat {
            if call >= max {
                break;
            }
            let row = &r.rows[call as usize];
            let rowid = getvalue(cx, &spi, &r, row, 0)?;
            if i == 0 {
                values[0] = rowid.clone();
                if !first && last == rowid {
                    skip = true;
                    break;
                }
            }
            if rowid == values[0] {
                values[1 + i] = getvalue(cx, &spi, &r, row, 2)?;
                if i < ncat - 1 {
                    call += 1;
                }
            } else {
                call -= 1;
                break;
            }
        }
        if !skip {
            out.push(build(cx, &spi, &ret, &values)?);
        }
        last = values[0].clone();
        first = false;
        call += 1;
    }
    rows(out)
}

/// Category names are cut at NAMEDATALEN - 1 bytes (`crosstab_HashTableLookup`).
fn key(s: &str) -> Vec<u8> {
    s.as_bytes()[..s.len().min(63)].to_vec()
}

#[allow(clippy::needless_range_loop)]
fn crosstab_hash(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let (sql, cats_sql) = (arg(a, 0), arg(a, 1));
    let ret = result_desc(cx)?;
    if ret.len() < 2 {
        return Err(mismatch("invalid crosstab return type")
            .detail("Return row must have at least two columns.", vec![]));
    }
    let spi = spi(cx)?;
    // load_categories_hash
    let mut cats: HashMap<Vec<u8>, usize> = HashMap::new();
    let c = exec(&spi, &cats_sql)?;
    if c.kind == SpiKind::Select && !c.rows.is_empty() {
        if c.columns.len() != 1 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid crosstab categories query"
            )
            .detail("The query must return one column.", vec![]));
        }
        for (i, row) in c.rows.iter().enumerate() {
            let Some(name) = getvalue(cx, &spi, &c, row, 0)? else {
                return Err(error!(
                    sqlstate::NULL_VALUE_NOT_ALLOWED,
                    "crosstab category value must not be null"
                ));
            };
            if cats.insert(key(&name), i).is_some() {
                return Err(error!(
                    sqlstate::DUPLICATE_OBJECT,
                    "duplicate category name"
                ));
            }
        }
    }
    // get_crosstab_tuplestore
    let r = exec(&spi, &sql)?;
    let mut out = Vec::new();
    if r.kind == SpiKind::Select && !r.rows.is_empty() {
        let ncols = r.columns.len();
        if cats.is_empty() {
            return Err(error!(
                sqlstate::CARDINALITY_VIOLATION,
                "crosstab categories query must return at least one row"
            ));
        }
        if ncols < 3 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid crosstab source data query"
            )
            .detail(
                "The query must return at least 3 columns: row_name, category, and value.",
                vec![],
            ));
        }
        let result_ncols = (ncols - 2) + cats.len();
        if ret.len() != result_ncols {
            return Err(mismatch("invalid crosstab return type").detail(
                "Return row must have %d columns, not %d.",
                args![result_ncols as i32, ret.len() as i32],
            ));
        }
        let mut values: Strs = vec![None; result_ncols];
        let mut last: Option<String> = None;
        for (i, row) in r.rows.iter().enumerate() {
            let rowid = getvalue(cx, &spi, &r, row, 0)?;
            if i == 0 || last != rowid {
                if i > 0 {
                    out.push(build(cx, &spi, &ret, &values)?);
                    values.iter_mut().for_each(|v| *v = None);
                }
                values[0] = rowid.clone();
                for j in 1..ncols - 2 {
                    values[j] = getvalue(cx, &spi, &r, row, j)?;
                }
            }
            if let Some(cat) = getvalue(cx, &spi, &r, row, ncols - 2)?
                && let Some(&idx) = cats.get(&key(&cat))
            {
                values[idx + ncols - 2] = getvalue(cx, &spi, &r, row, ncols - 1)?;
            }
            last = rowid;
        }
        out.push(build(cx, &spi, &ret, &values)?);
    }
    rows(out)
}

// ---- connectby ----

struct Cb<'a, 'b, 'c> {
    cx: &'a FnCx<'b, 'c>,
    spi: Spi<'c>,
    desc: Vec<(Oid, i32)>,
    relname: String,
    key_fld: String,
    parent_key_fld: String,
    orderby_fld: Option<String>,
    delim: String,
    max_depth: i32,
    show_branch: bool,
    show_serial: bool,
    serial: i32,
    out: Vec<Row>,
}

/// validateConnectbyTupleDesc
fn validate_connectby(cx: &FnCx, td: &[(Oid, i32)], branch: bool, serial: bool) -> Result<()> {
    let bad = || mismatch("invalid connectby return type");
    let expected = if branch { 4 } else { 3 } + serial as usize;
    if td.len() != expected {
        return Err(bad().detail(
            "Return row must have %d columns, not %d.",
            args![expected as i32, td.len() as i32],
        ));
    }
    let be = |t| crate::analyze::format_type_be(cx.io.cat, cx.io.sp, t);
    if td[2].0 != INT4 {
        return Err(bad().detail(
            "Third return column (depth) must be type %s.",
            args![be(INT4)],
        ));
    }
    if branch && td[3].0 != TEXT {
        return Err(bad().detail(
            "Fourth return column (branch) must be type %s.",
            args![be(TEXT)],
        ));
    }
    if branch && serial && td[4].0 != INT4 {
        return Err(bad().detail(
            "Fifth return column (serial) must be type %s.",
            args![be(INT4)],
        ));
    }
    if !branch && serial && td[3].0 != INT4 {
        return Err(bad().detail(
            "Fourth return column (serial) must be type %s.",
            args![be(INT4)],
        ));
    }
    Ok(())
}

/// compatConnectbyTupleDescs
fn compat_connectby(cx: &FnCx, ret: &[(Oid, i32)], sql: &[SpiColumn]) -> Result<()> {
    if sql.len() < 2 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid connectby source data query"
        )
        .detail("The query must return at least two columns.", vec![]));
    }
    for (i, what) in [
        "Source key type %s does not match return key type %s.",
        "Source parent key type %s does not match return parent key type %s.",
    ]
    .into_iter()
    .enumerate()
    {
        if typ_differs(ret[i], &sql[i]) {
            return Err(mismatch("invalid connectby return type").detail(
                what,
                args![
                    fmt(cx, sql[i].typ, sql[i].typmod),
                    fmt(cx, ret[i].0, ret[i].1)
                ],
            ));
        }
    }
    Ok(())
}

impl Cb<'_, '_, '_> {
    fn push(&mut self, mut vals: Strs, level: i32, branch: &str) -> Result<()> {
        vals.push(Some(level.to_string()));
        if self.show_branch {
            vals.push(Some(branch.to_string()));
        }
        if self.show_serial {
            vals.push(Some(self.serial.to_string()));
            self.serial += 1;
        }
        let row = build(self.cx, &self.spi, &self.desc, &vals)?;
        self.out.push(row);
        Ok(())
    }

    // matches contrib/tablefunc/tablefunc.c build_tuplestore_recursively
    fn recurse(&mut self, start_with: &str, branch: &str, mut level: i32) -> Result<()> {
        if self.max_depth > 0 && level > self.max_depth {
            return Ok(());
        }
        let (k, p) = (&self.key_fld, &self.parent_key_fld);
        let mut sql = format!(
            "SELECT {k}, {p} FROM {} WHERE {p} = {} AND {k} IS NOT NULL AND {k} <> {p}",
            self.relname,
            crate::contribtrig::quote_literal(start_with),
        );
        if self.show_serial {
            sql += &format!(" ORDER BY {}", self.orderby_fld.as_deref().unwrap_or(""));
        }
        if level == 0 {
            self.push(vec![Some(start_with.into()), None], level, start_with)?;
            level += 1;
        }
        let r = exec(&self.spi, &sql)?;
        if r.kind != SpiKind::Select || r.rows.is_empty() {
            return Ok(());
        }
        compat_connectby(self.cx, &self.desc, &r.columns)?;
        let chk_branch = format!("{0}{branch}{0}", self.delim);
        for row in &r.rows {
            let key = getvalue(self.cx, &self.spi, &r, row, 0)?;
            let parent = getvalue(self.cx, &self.spi, &r, row, 1)?;
            let mut cur = branch.to_string();
            if let Some(key) = &key {
                if chk_branch.contains(&format!("{0}{key}{0}", self.delim)) {
                    return Err(error!(
                        sqlstate::INVALID_RECURSION,
                        "infinite recursion detected"
                    ));
                }
                cur += &format!("{}{key}", self.delim);
            }
            self.push(vec![key.clone(), parent], level, &cur)?;
            if let Some(key) = key {
                self.recurse(&key, &cur, level + 1)?;
            }
        }
        Ok(())
    }
}

fn connectby(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    // connectby_text: (rel, key, parent, start, depth [, delim]);
    // connectby_text_serial: (rel, key, parent, orderby, start, depth [, delim])
    let serial = a.len() >= 6 && cx.argtypes.get(4) == Some(&TEXT);
    let o = serial as usize;
    let show_branch = a.len() == 6 + o;
    let desc = result_desc(cx)?;
    validate_connectby(cx, &desc, show_branch, serial)?;
    let mut cb = Cb {
        cx,
        spi: spi(cx)?,
        desc,
        relname: arg(a, 0),
        key_fld: arg(a, 1),
        parent_key_fld: arg(a, 2),
        orderby_fld: serial.then(|| arg(a, 3)),
        delim: if show_branch {
            arg(a, 5 + o)
        } else {
            "~".into()
        },
        max_depth: a[4 + o].as_ref().unwrap().as_i32(),
        show_branch,
        show_serial: serial,
        serial: 1,
        out: Vec::new(),
    };
    let start = arg(a, 3 + o);
    cb.recurse(&start, &start, 0)?;
    rows(cb.out)
}

pub fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        "normal_rand" => Native::Set(normal_rand),
        "crosstab" => Native::Set(crosstab),
        "crosstab_hash" => Native::Set(crosstab_hash),
        "connectby_text" | "connectby_text_serial" => Native::Set(connectby),
        _ => return None,
    })
}
