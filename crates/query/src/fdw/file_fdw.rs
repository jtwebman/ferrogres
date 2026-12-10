//! contrib/file_fdw (matches contrib/file_fdw/file_fdw.c): foreign tables
//! read from a file or a program's output by COPY FROM's code
//! ([`crate::copy::begin_copy_from`]).

use super::{FdwRoutine, ForeignPath, ForeignRel, ForeignScanState, RelSize};
use crate::copy::{CopyReader, Next};
use crate::exec::ExecCx;
use crate::exec::expr::Row;
use crate::nodes::{Expr, ForeignScan};
use crate::plan::cost::{Params, QualCost};
use catalog::{CatalogSnapshot, PG_FOREIGN_TABLE};
use errors::{Result, error, sqlstate};
use parser::ast::{DefElem, Node};
use storage::Oid;

const PG_ATTRIBUTE: Oid = 1249;
const ROLE_PG_READ_SERVER_FILES: Oid = 4569;
const ROLE_PG_EXECUTE_SERVER_PROGRAM: Oid = 4571;
const BLCKSZ: u64 = storage::BLCKSZ as u64;

/// `valid_options`: the options and the catalog they may be set in.
const VALID_OPTIONS: &[(&str, Oid)] = &[
    ("filename", PG_FOREIGN_TABLE),
    ("program", PG_FOREIGN_TABLE),
    ("format", PG_FOREIGN_TABLE),
    ("header", PG_FOREIGN_TABLE),
    ("delimiter", PG_FOREIGN_TABLE),
    ("quote", PG_FOREIGN_TABLE),
    ("escape", PG_FOREIGN_TABLE),
    ("null", PG_FOREIGN_TABLE),
    ("default", PG_FOREIGN_TABLE),
    ("encoding", PG_FOREIGN_TABLE),
    ("on_error", PG_FOREIGN_TABLE),
    ("log_verbosity", PG_FOREIGN_TABLE),
    ("reject_limit", PG_FOREIGN_TABLE),
    ("force_not_null", PG_ATTRIBUTE),
    ("force_null", PG_ATTRIBUTE),
];

fn def(name: &str, arg: Node) -> DefElem {
    DefElem {
        defnamespace: None,
        defname: name.to_string(),
        arg: Some(arg),
        defaction: Default::default(),
        location: -1,
    }
}

/// `file_fdw_validator`.
pub(crate) fn validator(
    cat: &CatalogSnapshot,
    role: Oid,
    _session: &crate::Session,
    options: &[String],
    catalog: Oid,
) -> Result<()> {
    let mut filename = None;
    let (mut force_not_null, mut force_null) = (false, false);
    let mut other = Vec::new();
    for item in options {
        let (name, value) = super::untransform(item);
        if !VALID_OPTIONS
            .iter()
            .any(|&(n, c)| c == catalog && n == name)
        {
            let valid: Vec<&str> = (VALID_OPTIONS.iter().filter(|o| o.1 == catalog))
                .map(|o| o.0)
                .collect();
            return Err(crate::foreigncmds::invalid_option(
                sqlstate::FDW_INVALID_OPTION_NAME,
                &name,
                &valid,
            ));
        }
        match name.as_str() {
            "filename" | "program" => {
                if filename.is_some() {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "conflicting or redundant options"
                    ));
                }
                let (need, rolename) = match name.as_str() {
                    "filename" => (ROLE_PG_READ_SERVER_FILES, "pg_read_server_files"),
                    _ => (ROLE_PG_EXECUTE_SERVER_PROGRAM, "pg_execute_server_program"),
                };
                if !cat.has_privs_of_role(role, need) {
                    return Err(error!(
                        sqlstate::INSUFFICIENT_PRIVILEGE,
                        "permission denied to set the \"%s\" option of a file_fdw foreign table",
                        name.as_str()
                    )
                    .detail(
                        "Only roles with privileges of the \"%s\" role may set this option.",
                        errors::args![rolename],
                    ));
                }
                filename = Some(value);
            }
            "force_not_null" | "force_null" => {
                let seen = match name.as_str() {
                    "force_not_null" => &mut force_not_null,
                    _ => &mut force_null,
                };
                if *seen {
                    return Err(
                        error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options").hint(
                            "Option \"%s\" supplied more than once for a column.",
                            errors::args![name.clone()],
                        ),
                    );
                }
                *seen = true;
                crate::copy::def_bool(&def(&name, Node::String(value)))?;
            }
            _ => other.push(def(&name, Node::String(value))),
        }
    }
    crate::copy::check_copy_from_options(&other)?;
    if catalog == PG_FOREIGN_TABLE && filename.is_none() {
        return Err(error!(
            sqlstate::FDW_DYNAMIC_PARAMETER_VALUE_NEEDED,
            "either filename or program is required for file_fdw foreign tables"
        ));
    }
    Ok(())
}

/// `fileGetOptions` without the column options: the file or program, and
/// the other options.
fn get_options(cat: &CatalogSnapshot, relid: Oid) -> Result<(String, bool, Vec<DefElem>)> {
    let mut file = None;
    let mut rest = Vec::new();
    for (n, v) in super::table_options(cat, relid) {
        match n.as_str() {
            "filename" | "program" if file.is_none() => file = Some((v, n == "program")),
            _ => rest.push(def(&n, Node::String(v))),
        }
    }
    let Some((name, is_program)) = file else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "either filename or program is required for file_fdw foreign tables"
        ));
    };
    Ok((name, is_program, rest))
}

/// `get_file_fdw_attribute_options`: FORCE_NOT_NULL and FORCE_NULL of
/// the columns that set them.
fn attribute_options(cx: &ExecCx, relid: Oid) -> Result<Vec<DefElem>> {
    let cat = cx.io.cat;
    let (mut fnn, mut fn_) = (Vec::new(), Vec::new());
    for a in cat.columns(relid).iter().filter(|a| !a.attisdropped) {
        for item in cat.attribute_options(cx.xact, relid, a.attnum, "attfdwoptions")? {
            let (n, v) = super::untransform(&item);
            let list = match n.as_str() {
                "force_not_null" => &mut fnn,
                "force_null" => &mut fn_,
                _ => continue,
            };
            if crate::copy::def_bool(&def(&n, Node::String(v)))? {
                list.push(Node::String(a.attname.clone()));
            }
        }
    }
    let mut out = Vec::new();
    if !fnn.is_empty() {
        out.push(def("force_not_null", Node::List(fnn)));
    }
    if !fn_.is_empty() {
        out.push(def("force_null", Node::List(fn_)));
    }
    Ok(out)
}

/// The file's size, or `None` for a program or a file `stat` can't see.
fn file_size(name: &str, is_program: bool) -> Option<u64> {
    (!is_program)
        .then(|| std::fs::metadata(name).ok().map(|m| m.len()))
        .flatten()
}

fn clamp_row_est(n: f64) -> f64 {
    crate::plan::cost::clamp_row_est(n)
}

/// `check_selective_binary_conversion`: the columns to convert, if not all.
fn selective_columns(cat: &CatalogSnapshot, relid: Oid, cols: &[i16]) -> Option<Vec<String>> {
    let binary = (cat
        .foreign_table(relid)
        .and_then(|f| f.ftoptions.as_deref()))
    .into_iter()
    .flatten()
    .map(|o| super::untransform(o))
    .find(|(n, _)| n == "format")
    .is_some_and(|(_, v)| v == "binary");
    if binary || cols.contains(&0) {
        return None;
    }
    let attrs = cat.columns(relid);
    let mut names = Vec::new();
    for &a in cols.iter().filter(|&&a| a > 0) {
        let att = &attrs[a as usize - 1];
        if !att.attisdropped && att.attgenerated == 0 && !names.contains(&att.attname) {
            names.push(att.attname.clone());
        }
    }
    let numattrs = attrs.iter().filter(|a| !a.attisdropped).count();
    (numattrs != names.len()).then_some(names)
}

pub(crate) struct FileFdw;

impl FdwRoutine for FileFdw {
    /// `fileGetForeignRelSize`, `estimate_size`.
    fn get_rel_size(&self, rel: &ForeignRel) -> RelSize {
        let size = get_options(rel.cat, rel.relid)
            .ok()
            .and_then(|(name, prog, _)| file_size(&name, prog))
            .unwrap_or(10 * BLCKSZ);
        let pages = size.div_ceil(BLCKSZ).max(1) as f64;
        let (relpages, reltuples) = rel
            .cat
            .rel(rel.relid)
            .map_or((0, -1.0), |r| (r.relpages, r.reltuples as f64));
        let tuples = if reltuples >= 0.0 && relpages > 0 {
            clamp_row_est(reltuples / relpages as f64 * pages)
        } else {
            // MAXALIGN(width) + MAXALIGN(SizeofHeapTupleHeader)
            let width = (rel.width.max(0) as u64).next_multiple_of(8) + 24;
            clamp_row_est(size as f64 / width as f64)
        };
        RelSize { tuples, pages }
    }

    /// `fileGetForeignPaths`, `estimate_costs`.
    fn get_paths(
        &self,
        _rel: &ForeignRel,
        size: &RelSize,
        restrict: QualCost,
        _retrieved: f64,
        cp: &Params,
        _scan: &ForeignScan,
    ) -> Vec<ForeignPath> {
        let startup = restrict.startup;
        let cpu_per_tuple = cp.cpu_tuple_cost * 10.0 + restrict.per_tuple;
        let run = cp.seq_page_cost * size.pages + cpu_per_tuple * size.tuples;
        vec![ForeignPath {
            startup,
            total: startup + run,
            rows: None,
        }]
    }

    /// `fileGetForeignPlan`: every qual stays; `fdw_private` carries
    /// `convert_selectively` (fileGetForeignPaths').
    fn get_plan(
        &self,
        rel: &ForeignRel,
        quals: Vec<Expr>,
    ) -> Result<(Vec<Expr>, Vec<String>, Vec<Expr>)> {
        // the reltarget's columns and the quals' (attrs_used)
        let mut cols = rel.cols.to_vec();
        for v in quals.iter().flat_map(|q| q.vars()) {
            if v.varlevelsup == 0 && !cols.contains(&v.varattno) {
                cols.push(v.varattno);
            }
        }
        let private = match selective_columns(rel.cat, rel.relid, &cols) {
            Some(names) => std::iter::once("convert_selectively".to_string())
                .chain(names)
                .collect(),
            None => Vec::new(),
        };
        Ok((quals, private, Vec::new()))
    }

    /// `fileBeginForeignScan`.
    fn begin_scan(
        &self,
        cx: &ExecCx,
        relid: Oid,
        _cols: &[i16],
        scan: &ForeignScan,
        _args: &[(Oid, Option<types::Datum>)],
    ) -> Result<Box<dyn ForeignScanState>> {
        let (name, is_program, mut options) = get_options(cx.io.cat, relid)?;
        options.extend(attribute_options(cx, relid)?);
        if let Some((_, cols)) = scan.private.split_first() {
            let cols = cols.iter().map(|c| Node::String(c.clone())).collect();
            options.push(def("convert_selectively", Node::List(cols)));
        }
        let rd = crate::copy::begin_copy_from(cx, relid, &name, is_program, &options)?;
        Ok(Box::new(FileScan { rd, name }))
    }

    /// `fileExplainForeignScan`.
    fn explain_scan(
        &self,
        cat: &CatalogSnapshot,
        relid: Oid,
        _scan: &crate::nodes::ForeignScan,
        costs: bool,
        _verbose: bool,
        _names: &dyn Fn(usize) -> (Oid, String),
        out: &mut crate::explain::format::Out,
    ) {
        let Ok((name, is_program, _)) = get_options(cat, relid) else {
            return;
        };
        out.text(
            if is_program {
                "Foreign Program"
            } else {
                "Foreign File"
            },
            &name,
        );
        if costs && let Some(n) = file_size(&name, is_program) {
            out.integer("Foreign File Size", Some("b"), n as i64);
        }
    }

    /// `fileAnalyzeForeignTable`.
    fn analyze_table(&self, cat: &CatalogSnapshot, relid: Oid) -> Result<Option<u32>> {
        let (name, is_program, _) = get_options(cat, relid)?;
        if is_program {
            return Ok(None);
        }
        let m = std::fs::metadata(&name).map_err(|e| {
            error!(
                crate::copy::file_code(&e),
                "could not stat file \"%s\": %m",
                name.as_str(),
                crate::copy::strerror(&e)
            )
        })?;
        Ok(Some(m.len().div_ceil(BLCKSZ).max(1) as u32))
    }

    /// `file_acquire_sample_rows`. ponytail: the "file contains %.0f rows"
    /// message of ANALYZE VERBOSE isn't sent.
    fn acquire_sample_rows(
        &self,
        cx: &ExecCx,
        relid: Oid,
        targrows: usize,
    ) -> Result<(Vec<Row>, f64)> {
        let (name, is_program, mut options) = get_options(cx.io.cat, relid)?;
        options.extend(attribute_options(cx, relid)?);
        let mut rd = crate::copy::begin_copy_from(cx, relid, &name, is_program, &options)?;
        let mut rows = Vec::new();
        let mut total = 0u64;
        // reservoir sampling (Algorithm R, as analyzestats' heap sampler)
        let mut rng = (relid as u64) << 32 | (std::process::id() as u64) | 1;
        loop {
            cx.check_cancel()?;
            // (reject_limit is ignored here, so that ANALYZE still sees
            // the valid rows)
            let row = match rd.next(cx) {
                Ok(Next::Row(r)) => r,
                Ok(Next::Skipped) => continue,
                Ok(Next::Eof) => break,
                Err(e) => return Err(with_context(e, &rd)),
            };
            total += 1;
            if rows.len() < targrows {
                rows.push(row);
                continue;
            }
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let k = (rng % total) as usize;
            if k < targrows {
                rows[k] = row;
            }
        }
        cx.notices.borrow_mut().append(&mut rd.notices);
        if let Some(n) = rd.end(&name)? {
            cx.notices.borrow_mut().push(n);
        }
        Ok((rows, total as f64))
    }
}

/// An error while reading gets the line's context (`CopyFromErrorCallback`).
fn with_context(mut e: errors::PgError, rd: &CopyReader) -> errors::PgError {
    if e.context.is_none() && e.code != sqlstate::QUERY_CANCELED {
        e.context = Some(rd.context());
    }
    e
}

/// `FileFdwExecutionState`.
struct FileScan {
    rd: CopyReader<'static>,
    name: String,
}

impl ForeignScanState for FileScan {
    /// `fileIterateForeignScan`.
    fn iterate(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        loop {
            cx.check_cancel()?;
            let r = self.rd.next(cx);
            cx.notices.borrow_mut().append(&mut self.rd.notices);
            match r {
                Ok(Next::Row(row)) => return Ok(Some(row)),
                Ok(Next::Eof) => return Ok(None),
                Ok(Next::Skipped) => self
                    .rd
                    .check_reject_limit()
                    .map_err(|e| with_context(e, &self.rd))?,
                Err(e) => return Err(with_context(e, &self.rd)),
            }
        }
    }

    /// `fileEndForeignScan`.
    fn end(&mut self, cx: &ExecCx) -> Result<()> {
        if let Some(n) = self.rd.end(&self.name)? {
            cx.notices.borrow_mut().push(n);
        }
        Ok(())
    }
}
