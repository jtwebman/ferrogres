//! contrib/file_fdw (matches contrib/file_fdw/file_fdw.c): foreign tables
//! read from a file or a program's output by COPY FROM's code
//! ([`ext::Cx::copy_from`]), on the extension API's [`fdw::Fdw`].

use ext::fdw::{self, CopyNext, CopyOption, CopySource, ForeignTable, catalog};
use ext::{Cx, Datum, Function, Library, Registry, Result, args, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "file_fdw",
    register,
};

fn register(r: &mut Registry) {
    r.add("file_fdw_handler", Function::Fdw(&FileFdw));
    r.add("file_fdw_validator", Function::WithCx(validator));
}

const BLCKSZ: u64 = ext::storage::BLCKSZ as u64;

/// `valid_options`: the options and the catalog they may be set in.
const VALID_OPTIONS: &[(&str, ext::Oid)] = &[
    ("filename", catalog::FOREIGN_TABLE),
    ("program", catalog::FOREIGN_TABLE),
    ("format", catalog::FOREIGN_TABLE),
    ("header", catalog::FOREIGN_TABLE),
    ("delimiter", catalog::FOREIGN_TABLE),
    ("quote", catalog::FOREIGN_TABLE),
    ("escape", catalog::FOREIGN_TABLE),
    ("null", catalog::FOREIGN_TABLE),
    ("default", catalog::FOREIGN_TABLE),
    ("encoding", catalog::FOREIGN_TABLE),
    ("on_error", catalog::FOREIGN_TABLE),
    ("log_verbosity", catalog::FOREIGN_TABLE),
    ("reject_limit", catalog::FOREIGN_TABLE),
    ("force_not_null", catalog::ATTRIBUTE),
    ("force_null", catalog::ATTRIBUTE),
];

/// `defGetBoolean` of a string option.
fn def_bool(name: &str, v: &str) -> Result<bool> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "on" => Ok(true),
        "false" | "off" => Ok(false),
        _ => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires a Boolean value", name
        )),
    }
}

/// `file_fdw_validator(text[], oid)`.
fn validator(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let items = match a.first().cloned().flatten() {
        Some(d) => ext::array::Array::decode(d.as_bytes(), &ext::array::TEXT)?.items,
        None => Vec::new(),
    };
    let catalog = a.get(1).cloned().flatten().map_or(0, |d| d.as_oid());
    let items: Vec<String> = (items.iter().flatten())
        .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned())
        .collect();
    let mut filename = false;
    let (mut force_not_null, mut force_null) = (false, false);
    let mut other = Vec::new();
    for (name, value) in fdw::parse_options(items.iter().map(String::as_str)) {
        if !VALID_OPTIONS
            .iter()
            .any(|&(n, c)| c == catalog && n == name)
        {
            let valid: Vec<&str> = (VALID_OPTIONS.iter().filter(|o| o.1 == catalog))
                .map(|o| o.0)
                .collect();
            return Err(fdw::invalid_option(&name, &valid));
        }
        match name.as_str() {
            "filename" | "program" => {
                if filename {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "conflicting or redundant options"
                    ));
                }
                let role = match name.as_str() {
                    "filename" => "pg_read_server_files",
                    _ => "pg_execute_server_program",
                };
                if !cx.has_privs_of_role(role)? {
                    return Err(error!(
                        sqlstate::INSUFFICIENT_PRIVILEGE,
                        "permission denied to set the \"%s\" option of a file_fdw foreign table",
                        name.as_str()
                    )
                    .detail(
                        "Only roles with privileges of the \"%s\" role may set this option.",
                        args![role],
                    ));
                }
                filename = true;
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
                            args![name.clone()],
                        ),
                    );
                }
                *seen = true;
                def_bool(&name, &value)?;
            }
            _ => other.push(CopyOption::Value(name, value)),
        }
    }
    cx.check_copy_options(&other)?;
    if catalog == catalog::FOREIGN_TABLE && !filename {
        return Err(error!(
            sqlstate::FDW_DYNAMIC_PARAMETER_VALUE_NEEDED,
            "either filename or program is required for file_fdw foreign tables"
        ));
    }
    Ok(None)
}

/// `fileGetOptions` without the column options: the file or program, and
/// the other options.
fn get_options(t: &ForeignTable) -> Result<(CopySource, Vec<CopyOption>)> {
    let mut file = None;
    let mut rest = Vec::new();
    for (n, v) in t.all_options() {
        match n.as_str() {
            "filename" if file.is_none() => file = Some(CopySource::File(v.clone())),
            "program" if file.is_none() => file = Some(CopySource::Program(v.clone())),
            _ => rest.push(CopyOption::Value(n.clone(), v.clone())),
        }
    }
    let Some(file) = file else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "either filename or program is required for file_fdw foreign tables"
        ));
    };
    Ok((file, rest))
}

/// `get_file_fdw_attribute_options`: FORCE_NOT_NULL and FORCE_NULL of
/// the columns that set them.
fn attribute_options(cx: &dyn Cx, t: &ForeignTable) -> Result<Vec<CopyOption>> {
    let (mut fnn, mut fn_) = (Vec::new(), Vec::new());
    for a in t.columns.iter().filter(|a| !a.dropped) {
        for (n, v) in cx.fdw_column_options(t.relid, a.attnum)? {
            let list = match n.as_str() {
                "force_not_null" => &mut fnn,
                "force_null" => &mut fn_,
                _ => continue,
            };
            if def_bool(&n, &v)? {
                list.push(a.name.clone());
            }
        }
    }
    let mut out = Vec::new();
    if !fnn.is_empty() {
        out.push(CopyOption::List("force_not_null".into(), fnn));
    }
    if !fn_.is_empty() {
        out.push(CopyOption::List("force_null".into(), fn_));
    }
    Ok(out)
}

/// The file's size, or `None` for a program or a file `stat` can't see.
fn file_size(src: &CopySource) -> Option<u64> {
    match src {
        CopySource::File(f) => std::fs::metadata(f).ok().map(|m| m.len()),
        CopySource::Program(_) => None,
    }
}

fn source_name(src: &CopySource) -> &str {
    match src {
        CopySource::File(s) | CopySource::Program(s) => s,
    }
}

/// `check_selective_binary_conversion`: the columns to convert, if not all.
fn selective_columns(t: &ForeignTable, cols: &[i16]) -> Option<Vec<String>> {
    let binary = fdw::option(&t.options, "format") == Some("binary");
    if binary || cols.contains(&0) {
        return None;
    }
    let mut names = Vec::new();
    for &a in cols.iter().filter(|&&a| a > 0) {
        let att = &t.columns[a as usize - 1];
        if !att.dropped && !att.generated && !names.contains(&att.name) {
            names.push(att.name.clone());
        }
    }
    let numattrs = t.columns.iter().filter(|a| !a.dropped).count();
    (numattrs != names.len()).then_some(names)
}

/// The reader of a scan or sample.
fn begin(
    cx: &dyn Cx,
    t: &ForeignTable,
    convert: Option<Vec<String>>,
) -> Result<(fdw::CopyFrom, CopySource)> {
    let (src, mut options) = get_options(t)?;
    options.extend(attribute_options(cx, t)?);
    if let Some(cols) = convert {
        options.push(CopyOption::List("convert_selectively".into(), cols));
    }
    Ok((cx.copy_from(t.relid, &src, &options)?, src))
}

struct FileFdw;

impl fdw::Fdw for FileFdw {
    /// `fileGetForeignRelSize`, `estimate_size`.
    fn get_rel_size(&self, _cx: &dyn Cx, rel: &fdw::ForeignRel) -> Result<fdw::RelSize> {
        let t = rel.table;
        let size = (get_options(t).ok())
            .and_then(|(src, _)| file_size(&src))
            .unwrap_or(10 * BLCKSZ);
        let pages = size.div_ceil(BLCKSZ).max(1) as f64;
        let tuples = if t.reltuples >= 0.0 && t.relpages > 0 {
            fdw::clamp_row_est(t.reltuples / t.relpages as f64 * pages)
        } else {
            // MAXALIGN(width) + MAXALIGN(SizeofHeapTupleHeader)
            let width = (rel.width.max(0) as u64).next_multiple_of(8) + 24;
            fdw::clamp_row_est(size as f64 / width as f64)
        };
        Ok(fdw::RelSize { tuples, pages })
    }

    /// `fileGetForeignPaths`, `estimate_costs`.
    fn get_paths(
        &self,
        _cx: &dyn Cx,
        _rel: &fdw::ForeignRel,
        p: &fdw::PathCx,
    ) -> Result<Vec<fdw::ForeignPath>> {
        let startup = p.restrict_cost.startup;
        let cpu_per_tuple = p.costs.cpu_tuple_cost * 10.0 + p.restrict_cost.per_tuple;
        let run = p.costs.seq_page_cost * p.size.pages + cpu_per_tuple * p.size.tuples;
        Ok(vec![fdw::ForeignPath {
            startup_cost: startup,
            total_cost: startup + run,
            ..Default::default()
        }])
    }

    /// `fileGetForeignPlan`: every qual stays; `fdw_private` carries
    /// `convert_selectively` (fileGetForeignPaths').
    fn get_plan(
        &self,
        _cx: &dyn Cx,
        rel: &fdw::ForeignRel,
        _path: Option<&fdw::ForeignPath>,
        quals: &[fdw::Expr],
    ) -> Result<fdw::ForeignPlan> {
        // the reltarget's columns and the quals' (attrs_used)
        let mut cols = rel.attrs.to_vec();
        for v in quals.iter().flat_map(|q| q.vars()) {
            if v.levelsup == 0 && !cols.contains(&v.attno) {
                cols.push(v.attno);
            }
        }
        let private = match selective_columns(rel.table, &cols) {
            Some(names) => std::iter::once("convert_selectively".to_string())
                .chain(names)
                .collect(),
            None => Vec::new(),
        };
        Ok(fdw::ForeignPlan {
            local_quals: (0..quals.len()).collect(),
            private,
            exprs: Vec::new(),
        })
    }

    /// `fileBeginForeignScan`.
    fn begin_scan(&self, cx: &dyn Cx, scan: &fdw::ScanDesc) -> Result<Box<dyn fdw::ForeignScan>> {
        let convert = (scan.private.split_first()).map(|(_, cols)| cols.to_vec());
        let (rd, _) = begin(cx, scan.table, convert.clone())?;
        Ok(Box::new(FileScan {
            rd: Some(rd),
            table: scan.table.clone(),
            convert,
        }))
    }

    /// `fileExplainForeignScan`.
    fn explain_scan(
        &self,
        _cx: &dyn Cx,
        scan: &fdw::ScanDesc,
        es: &mut dyn ext::hooks::ExplainState,
    ) -> Result<()> {
        let Ok((src, _)) = get_options(scan.table) else {
            return Ok(());
        };
        let label = match src {
            CopySource::Program(_) => "Foreign Program",
            CopySource::File(_) => "Foreign File",
        };
        es.property_text(label, source_name(&src));
        if es.costs()
            && let Some(n) = file_size(&src)
        {
            es.property_integer("Foreign File Size", Some("b"), n as i64);
        }
        Ok(())
    }

    /// `fileAnalyzeForeignTable`.
    fn analyze(&self, _cx: &dyn Cx, t: &ForeignTable) -> Result<Option<u32>> {
        let CopySource::File(name) = get_options(t)?.0 else {
            return Ok(None);
        };
        let m = std::fs::metadata(&name).map_err(|e| {
            error!(
                ext::util::errcode_for_file_access(&e),
                "could not stat file \"%s\": %m",
                name.as_str(),
                ext::util::strerror(&e)
            )
        })?;
        Ok(Some(m.len().div_ceil(BLCKSZ).max(1) as u32))
    }

    /// `file_acquire_sample_rows`. ponytail: the "file contains %.0f rows"
    /// message of ANALYZE VERBOSE isn't sent.
    fn acquire_sample_rows(
        &self,
        cx: &dyn Cx,
        t: &ForeignTable,
        targrows: usize,
    ) -> Result<fdw::Sample> {
        let (mut rd, _) = begin(cx, t, None)?;
        let mut rows = Vec::new();
        let mut total = 0u64;
        // reservoir sampling (Algorithm R, as analyzestats' heap sampler)
        let mut rng = (t.relid as u64) << 32 | (std::process::id() as u64) | 1;
        loop {
            // (reject_limit is ignored here, so that ANALYZE still sees
            // the valid rows)
            let row = match cx.copy_from_next(&mut rd)? {
                CopyNext::Row(r) => r,
                CopyNext::Skipped => continue,
                CopyNext::Eof => break,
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
        cx.copy_from_end(rd)?;
        Ok(fdw::Sample {
            rows,
            total_rows: total as f64,
        })
    }
}

/// `FileFdwExecutionState`.
struct FileScan {
    rd: Option<fdw::CopyFrom>,
    table: ForeignTable,
    convert: Option<Vec<String>>,
}

impl fdw::ForeignScan for FileScan {
    /// `fileIterateForeignScan`.
    fn iterate(&mut self, cx: &dyn Cx) -> Result<Option<Vec<Option<Datum>>>> {
        let Some(rd) = self.rd.as_mut() else {
            return Ok(None);
        };
        loop {
            match cx.copy_from_next(rd)? {
                CopyNext::Row(row) => return Ok(Some(row)),
                CopyNext::Eof => return Ok(None),
                CopyNext::Skipped => cx.copy_from_check_reject_limit(rd)?,
            }
        }
    }

    /// `fileReScanForeignScan`: read the file again.
    fn rescan(&mut self, cx: &dyn Cx, _params: &[(ext::Oid, Option<Datum>)]) -> Result<()> {
        self.end(cx)?;
        self.rd = Some(begin(cx, &self.table, self.convert.clone())?.0);
        Ok(())
    }

    /// `fileEndForeignScan`.
    fn end(&mut self, cx: &dyn Cx) -> Result<()> {
        match self.rd.take() {
            Some(rd) => cx.copy_from_end(rd),
            None => Ok(()),
        }
    }
}
