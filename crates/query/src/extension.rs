//! CREATE, ALTER and DROP EXTENSION (src/backend/commands/extension.c).
//!
//! Control files and SQL scripts come from the `extension` directory of
//! the share directory (stock's, for now). A script runs statement by
//! statement through [`crate::spi::Spi`] with the extension's schema first
//! in the search path; the C functions it declares are bound to Rust
//! implementations by the `contrib` crate (see `exec::expr::implementation`).
//! Membership (`pg_depend` type `e`) is recorded after each statement, see
//! [`catalog::CatalogSnapshot::adopt_extension_members`].
//!
//! Not here: `ALTER EXTENSION ... SET SCHEMA`, `pg_extension_config_dump`,
//! initial privileges of members, the `extension_control_path` setting,
//! `CREATE EXTENSION ... FROM`.

use crate::QueryCtx;
use crate::analyze::Cx;
use crate::typecmds::describe;
use crate::utility::UtilityResult;
use catalog::{CatalogSnapshot, PG_EXTENSION, PgExtension, SearchPath};
use errors::{Arg, PgError, Result, args, error, report, sqlstate};
use parser::ast::{self, DefElem, Node, ObjectType, Stmt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use storage::Oid;

const PG_NAMESPACE: Oid = 2615;
const PG_PROC: Oid = 1255;
const PG_TYPE: Oid = 1247;
const PG_CLASS: Oid = 1259;
const BOOTSTRAP_SUPERUSERID: Oid = 10;

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreateExtension(_) | Stmt::AlterExtension(_) | Stmt::AlterExtensionContents(_) => {
            true
        }
        Stmt::Drop(d) => d.remove_type == ObjectType::Extension,
        Stmt::AlterObjectSchema(a) => a.object_type == ObjectType::Extension,
        Stmt::AlterObjectDepends(_) => true,
        _ => false,
    }
}

/// One `extension_control_path` entry: the macro (`$system`) or None, and
/// the directory holding the control files.
type Loc = (Option<String>, PathBuf);

/// The directories of the session's `extension_control_path`.
fn extension_dirs(ctx: &QueryCtx) -> Vec<Loc> {
    dirs_of(&ctx.guc.guc())
}

/// `get_extension_control_directories`.
pub(crate) fn dirs_of(g: &guc::Guc) -> Vec<Loc> {
    let system = dir_of(g);
    let ecp = g.get("extension_control_path").unwrap_or_default();
    if ecp.is_empty() {
        return vec![(Some("$system".into()), system)];
    }
    ecp.split(':')
        .map(|piece| {
            if piece == "$system" {
                (Some(piece.to_string()), system.clone())
            } else {
                (None, Path::new(piece).join("extension"))
            }
        })
        .collect()
}

/// `find_extension_control_filename`: the first directory with `name.control`
/// (the first one when there is none, so the read reports it).
fn find_control_dir(dirs: &[Loc], name: &str) -> Result<PathBuf> {
    for (_, d) in dirs {
        if !d.is_absolute() {
            return Err(error!(
                sqlstate::INVALID_NAME,
                "component in parameter \"%s\" is not an absolute path", "extension_control_path"
            ));
        }
        if d.join(format!("{name}.control")).is_file() {
            return Ok(d.clone());
        }
    }
    Ok(dirs.first().map(|l| l.1.clone()).unwrap_or_default())
}

fn extension_dir_from(share: Option<PathBuf>) -> PathBuf {
    share
        .or_else(|| {
            // a build tree's stock install (tests without a configured server)
            let base = Path::new(env!("CARGO_MANIFEST_DIR"));
            ["../..", "../../../..", "../../../../.."]
                .iter()
                .map(|up| base.join(up).join("build/pg-install/share/postgresql"))
                .find(|p| p.join("extension").is_dir())
        })
        .unwrap_or_default()
        .join("extension")
}

/// `ExtensionControlFile`.
#[derive(Clone, Debug)]
struct Control {
    name: String,
    /// The `extension` directory the primary file is in.
    control_dir: PathBuf,
    directory: Option<String>,
    default_version: Option<String>,
    module_pathname: Option<String>,
    comment: Option<String>,
    schema: Option<String>,
    relocatable: bool,
    superuser: bool,
    trusted: bool,
    requires: Vec<String>,
    no_relocate: Vec<String>,
}

/// `check_valid_extension_name` (`ext`) and `check_valid_version_name`.
fn check_valid_name(ext: bool, s: &str) -> Result<()> {
    macro_rules! bad {
        ($detail:literal) => {{
            let e = if ext {
                error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "invalid extension name: \"%s\"", s
                )
            } else {
                error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "invalid extension version name: \"%s\"", s
                )
            };
            return Err(e.detail($detail, args![]));
        }};
    }
    if s.is_empty() {
        if ext {
            bad!("Extension names must not be empty.")
        }
        bad!("Version names must not be empty.")
    }
    if s.contains("--") {
        if ext {
            bad!("Extension names must not contain \"--\".")
        }
        bad!("Version names must not contain \"--\".")
    }
    if s.starts_with('-') || s.ends_with('-') {
        if ext {
            bad!("Extension names must not begin or end with \"-\".")
        }
        bad!("Version names must not begin or end with \"-\".")
    }
    if s.contains('/') {
        if ext {
            bad!("Extension names must not contain directory separator characters.")
        }
        bad!("Version names must not contain directory separator characters.")
    }
    Ok(())
}

fn check_valid_extension_name(s: &str) -> Result<()> {
    check_valid_name(true, s)
}

fn check_valid_version_name(s: &str) -> Result<()> {
    check_valid_name(false, s)
}

/// `parse_bool` for the control file's flags.
fn parse_bool(item: &str, v: &str) -> Result<bool> {
    match v.to_ascii_lowercase().as_str() {
        "t" | "tr" | "tru" | "true" | "y" | "ye" | "yes" | "on" | "1" => Ok(true),
        "f" | "fa" | "fal" | "fals" | "false" | "n" | "no" | "of" | "off" | "0" => Ok(false),
        _ => Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "parameter \"%s\" requires a Boolean value", item
        )),
    }
}

fn name_list(item: &str, v: &str) -> Result<Vec<String>> {
    guc::split_identifier_string(v, b',', "UTF8").ok_or_else(|| {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "parameter \"%s\" must be a list of extension names", item
        )
    })
}

impl Control {
    /// `parse_extension_control_file`: the primary file, or (with
    /// `version`) the optional `name--version.control` overlay.
    fn parse(&mut self, version: Option<&str>) -> Result<()> {
        let file = match version {
            Some(v) => self
                .control_dir
                .join(format!("{}--{}.control", self.name, v)),
            None => self.control_dir.join(format!("{}.control", self.name)),
        };
        if !file.is_file() {
            if version.is_some() {
                return Ok(());
            }
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "extension \"%s\" is not available", &self.name
            )
            .hint(
                "The extension must first be installed on the system where PostgreSQL is running.",
                args![],
            ));
        }
        let path = file.to_string_lossy().into_owned();
        let (items, msgs, ok) = guc::parse_config_file(&path, true, None);
        if !ok {
            return Err(msgs.into_iter().next().unwrap_or_else(|| {
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "syntax error in file \"%s\"",
                    path.as_str()
                )
            }));
        }
        for it in items {
            let (n, v) = (it.name.as_str(), it.value.as_str());
            let aux_err = |n: &str| {
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "parameter \"%s\" cannot be set in a secondary extension control file", n
                )
            };
            match n {
                "directory" | "default_version" if version.is_some() => return Err(aux_err(n)),
                "directory" => self.directory = Some(v.into()),
                "default_version" => self.default_version = Some(v.into()),
                "module_pathname" => self.module_pathname = Some(v.into()),
                "comment" => self.comment = Some(v.into()),
                "schema" => self.schema = Some(v.into()),
                "relocatable" => self.relocatable = parse_bool(n, v)?,
                "superuser" => self.superuser = parse_bool(n, v)?,
                "trusted" => self.trusted = parse_bool(n, v)?,
                "encoding" => {
                    if catalog::encoding_by_name(v) < 0 {
                        return Err(error!(
                            sqlstate::UNDEFINED_OBJECT,
                            "\"%s\" is not a valid encoding name", v
                        ));
                    }
                }
                "requires" => self.requires = name_list(n, v)?,
                "no_relocate" => self.no_relocate = name_list(n, v)?,
                _ => {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "unrecognized parameter \"%s\" in file \"%s\"",
                        n,
                        path.as_str()
                    ));
                }
            }
        }
        if self.relocatable && self.schema.is_some() {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "parameter \"schema\" cannot be specified when \"relocatable\" is true"
            ));
        }
        Ok(())
    }

    /// `read_extension_control_file`.
    fn read(dirs: &[Loc], name: &str) -> Result<Control> {
        let mut c = Control {
            name: name.into(),
            control_dir: find_control_dir(dirs, name)?,
            directory: None,
            default_version: None,
            module_pathname: None,
            comment: None,
            schema: None,
            relocatable: false,
            superuser: true,
            trusted: false,
            requires: Vec::new(),
            no_relocate: Vec::new(),
        };
        c.parse(None)?;
        Ok(c)
    }

    /// `read_extension_aux_control_file`.
    fn aux(&self, version: &str) -> Result<Control> {
        let mut c = self.clone();
        c.parse(Some(version))?;
        Ok(c)
    }

    /// `get_extension_script_directory`.
    fn script_dir(&self) -> PathBuf {
        match &self.directory {
            None => self.control_dir.clone(),
            Some(d) if Path::new(d).is_absolute() => PathBuf::from(d),
            Some(d) => self
                .control_dir
                .parent()
                .map(|p| p.join(d))
                .unwrap_or_else(|| PathBuf::from(d)),
        }
    }

    /// `get_extension_script_filename`.
    fn script(&self, from: Option<&str>, to: &str) -> PathBuf {
        let n = match from {
            Some(f) => format!("{}--{}--{}.sql", self.name, f, to),
            None => format!("{}--{}.sql", self.name, to),
        };
        self.script_dir().join(n)
    }
}

/// `ExtensionVersionInfo`.
struct Ver {
    name: String,
    installable: bool,
    reachable: Vec<usize>,
}

/// `get_ext_ver_list`.
struct Versions(Vec<Ver>);

impl Versions {
    fn read(control: &Control) -> Versions {
        let mut v = Versions(Vec::new());
        let mut files: Vec<String> = std::fs::read_dir(control.script_dir())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        files.sort();
        let prefix = format!("{}--", control.name);
        for f in files {
            let Some(rest) = f.strip_prefix(&prefix).and_then(|r| r.strip_suffix(".sql")) else {
                continue;
            };
            match rest.split_once("--") {
                None => {
                    let i = v.info(rest);
                    v.0[i].installable = true;
                }
                Some((_, second)) if second.contains("--") => {}
                Some((a, b)) => {
                    let (i, j) = (v.info(a), v.info(b));
                    v.0[i].reachable.push(j);
                }
            }
        }
        v
    }

    /// `get_ext_ver_info`
    fn info(&mut self, name: &str) -> usize {
        if let Some(i) = self.0.iter().position(|v| v.name == name) {
            return i;
        }
        self.0.push(Ver {
            name: name.into(),
            installable: false,
            reachable: Vec::new(),
        });
        self.0.len() - 1
    }

    /// `find_update_path`: Dijkstra with unit weights; the version names
    /// to go through (the start excluded).
    fn update_path(
        &self,
        start: usize,
        target: usize,
        reject_indirect: bool,
    ) -> Option<Vec<String>> {
        let n = self.0.len();
        let mut dist = vec![usize::MAX; n];
        let mut known = vec![false; n];
        let mut prev: Vec<Option<usize>> = vec![None; n];
        dist[start] = 0;
        loop {
            let mut best: Option<usize> = None;
            for i in 0..n {
                if !known[i] && best.is_none_or(|b| dist[b] > dist[i]) {
                    best = Some(i);
                }
            }
            let Some(u) = best else { break };
            if dist[u] == usize::MAX {
                break;
            }
            known[u] = true;
            if u == target {
                break;
            }
            for &w in &self.0[u].reachable {
                if reject_indirect && self.0[w].installable {
                    continue;
                }
                let nd = dist[u] + 1;
                if nd < dist[w] {
                    dist[w] = nd;
                    prev[w] = Some(u);
                } else if nd == dist[w] && prev[w].is_some_and(|p| self.0[u].name < self.0[p].name)
                {
                    prev[w] = Some(u);
                }
            }
        }
        if !known[target] {
            return None;
        }
        let mut path = Vec::new();
        let mut v = target;
        while v != start {
            path.push(self.0[v].name.clone());
            v = prev[v]?;
        }
        path.reverse();
        Some(path)
    }

    /// `find_install_path`: the best installable start and the updates
    /// from it to `target`.
    fn install_path(&self, target: usize) -> Option<(usize, Vec<String>)> {
        if self.0[target].installable {
            return Some((target, Vec::new()));
        }
        let mut best: Option<(usize, Vec<String>)> = None;
        for (i, v) in self.0.iter().enumerate() {
            if !v.installable {
                continue;
            }
            let Some(path) = self.update_path(i, target, true) else {
                continue;
            };
            let better = match &best {
                None => true,
                Some((b, bp)) => {
                    path.len() < bp.len() || (path.len() == bp.len() && self.0[*b].name < v.name)
                }
            };
            if better {
                best = Some((i, path));
            }
        }
        best
    }
}

struct Run<'a, 'b> {
    ctx: &'a QueryCtx<'b>,
    sql: &'a str,
    dirs: Vec<Loc>,
    notices: Vec<PgError>,
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    if let Stmt::AlterObjectDepends(a) = stmt {
        return depends(sql, a, ctx);
    }
    let tag = match stmt {
        Stmt::CreateExtension(_) => "CREATE EXTENSION",
        Stmt::Drop(_) => "DROP EXTENSION",
        _ => "ALTER EXTENSION",
    };
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", tag
        ));
    }
    let mut r = Run {
        ctx,
        sql,
        dirs: extension_dirs(ctx),
        notices: Vec::new(),
    };
    match stmt {
        Stmt::CreateExtension(c) => r.create(c)?,
        Stmt::AlterExtension(a) => r.alter(a)?,
        Stmt::AlterExtensionContents(a) => r.contents(a)?,
        Stmt::Drop(d) => r.drop(d)?,
        Stmt::AlterObjectSchema(a) => r.set_schema(a)?,
        _ => unreachable!(),
    }
    Ok(UtilityResult {
        tag: tag.into(),
        // the session's catalogs were changed through `Session::set_catalog`
        catalog: None,
        notices: r.notices,
        rows: None,
    })
}

/// `extension_search_path_element_check`: no temp schemas or "$user".
fn extension_search_path_element_check(name: &str) -> Result<()> {
    if name.starts_with("pg_temp_")
        || name.starts_with("pg_toast_temp_")
        || name == "pg_temp"
        || name == "$user"
    {
        return Err(error!(
            sqlstate::RESERVED_NAME,
            "unacceptable extension schema name \"%s\"", name
        ));
    }
    Ok(())
}

/// `check_substitution_name`: `extname` is None for the owner's name.
fn check_substitution_name(name: &str, extname: Option<&str>) -> Result<()> {
    const QUOTING: &str = "\"$'\\";
    let code = sqlstate::INVALID_TEXT_REPRESENTATION;
    let bad = if name.contains(|c| QUOTING.contains(c)) {
        match extname {
            Some(e) => error!(
                code,
                "invalid character in extension \"%s\" schema: must not contain any of \"%s\"",
                e,
                QUOTING
            ),
            None => error!(
                code,
                "invalid character in extension owner: must not contain any of \"%s\"", QUOTING
            ),
        }
    } else if name.contains(['\n', '\r']) || ["--", "/*", "*/"].iter().any(|t| name.contains(t)) {
        match extname {
            Some(e) => error!(
                code,
                "invalid string in extension \"%s\" schema: must not contain newline, carriage return, \"--\", \"/*\", or \"*/\"",
                e
            ),
            None => error!(
                code,
                "invalid string in extension owner: must not contain newline, carriage return, \"--\", \"/*\", or \"*/\""
            ),
        }
    } else if ["@extowner@", "@extschema", "MODULE_PATHNAME"]
        .iter()
        .any(|t| name.contains(t))
    {
        match extname {
            Some(e) => error!(
                code,
                "invalid string in extension \"%s\" schema: must not contain \"@extowner@\", \"@extschema\", or \"MODULE_PATHNAME\"",
                e
            ),
            None => error!(
                code,
                "invalid string in extension owner: must not contain \"@extowner@\", \"@extschema\", or \"MODULE_PATHNAME\""
            ),
        }
    } else {
        return Ok(());
    };
    Err(bad)
}

/// `script_error_callback`: a syntax error position becomes an internal
/// query; otherwise the statement is context. `stmt` is the failing
/// statement's byte offset and length in `text` (None: raw parsing failed),
/// and a position in `e` is relative to the statement (or `text` if None).
/// Positions count bytes here (scripts are nearly always ASCII).
fn script_error_context(
    mut e: PgError,
    text: &str,
    stmt: Option<(usize, usize)>,
    file: &Path,
) -> PgError {
    let (mut location, mut len) = match stmt {
        Some((s, l)) => (Some(s), l),
        None => (None, 0),
    };
    let abs = e
        .position
        .take()
        .map(|p| p as usize + location.unwrap_or(0));
    let ctx = |e: &mut PgError, id: &'static str, args: Vec<Arg>| {
        *e = crate::exec::sqlfunc::add_context(e.clone(), errors::Msg { id, args });
    };
    let trim = |loc: usize, len: usize| {
        let end = if len == 0 {
            text.len()
        } else {
            (loc + len).min(text.len())
        };
        let s = &text[loc.min(end)..end];
        let lead = s.len() - s.trim_start().len();
        let t = s.trim();
        (loc + lead, t.len())
    };
    if let Some(pos) = abs.filter(|&p| p > 0) {
        if location.is_none_or(|l| pos < l || (len > 0 && pos > l + len)) {
            // semicolon-newline heuristic
            let b = text.as_bytes();
            let (mut lo, mut hi) = (0usize, 0usize);
            let mut i = 0;
            while i < b.len() {
                if b[i] == b';' {
                    if b.get(i + 1) == Some(&b'\r') {
                        i += 1;
                    }
                    if b.get(i + 1) == Some(&b'\n') {
                        let bkpt = i + 2;
                        if bkpt < pos {
                            lo = bkpt;
                        } else if bkpt > pos {
                            hi = bkpt - lo;
                            break;
                        }
                    }
                }
                i += 1;
            }
            location = Some(lo);
            len = hi;
        }
        let (l, n) = trim(location.unwrap(), len);
        location = Some(l);
        let p = pos.saturating_sub(l).min(n);
        e.internal_position = Some(p as u32);
        e.internal_query = Some(text[l..l + n].to_string());
    } else if let Some(l) = location {
        let (l, n) = trim(l, len);
        location = Some(l);
        ctx(&mut e, "SQL statement \"%s\"", args![&text[l..l + n]]);
    }
    let f = file
        .file_name()
        .map_or(String::new(), |f| f.to_string_lossy().into_owned());
    match location {
        Some(l) => {
            let line = 1 + text.as_bytes()[..l.min(text.len())]
                .iter()
                .filter(|&&c| c == b'\n')
                .count();
            ctx(
                &mut e,
                "extension script file \"%s\", near line %d",
                args![f, line as i32],
            );
        }
        None => ctx(&mut e, "extension script file \"%s\"", args![f]),
    }
    e
}

/// `checkMembershipInCurrentExtension`: a CREATE IF NOT EXISTS that found
/// an existing object may skip it only if the running script's extension owns it.
pub(crate) fn check_membership_in_current_extension(
    cx: &Cx,
    ctx: &QueryCtx,
    obj: catalog::ObjAddr,
) -> Result<()> {
    membership(cx, ctx, obj, false)
}

/// `recordDependencyOnCurrentExtension(obj, isReplace = true)`: replacing
/// an existing object requires that the running script's extension owns it.
pub(crate) fn check_replace_in_current_extension(
    cx: &Cx,
    ctx: &QueryCtx,
    obj: catalog::ObjAddr,
) -> Result<()> {
    membership(cx, ctx, obj, true)
}

fn membership(cx: &Cx, ctx: &QueryCtx, obj: catalog::ObjAddr, replace: bool) -> Result<()> {
    let cur = ctx.session.creating_extension.get();
    if cur == 0 {
        return Ok(());
    }
    let old = cx.cat.extension_of_object(ctx.xact, obj)?;
    if old == Some(cur) {
        return Ok(());
    }
    let name = |o: Oid| {
        cx.cat
            .extension_by_oid(o)
            .map_or("", |e| e.extname.as_str())
    };
    let d = Arg::Msg(describe(cx, obj));
    if let (true, Some(o)) = (replace, old) {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "%s is already a member of extension \"%s\"",
            d,
            name(o)
        ));
    }
    let e = error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "%s is not a member of extension \"%s\"",
        d,
        name(cur)
    );
    Err(if replace {
        e.detail(
            "An extension is not allowed to replace an object that it does not own.",
            args![],
        )
    } else {
        e.detail(
            "An extension may only use CREATE ... IF NOT EXISTS to skip object creation if the conflicting object is one that it already owns.",
            args![],
        )
    })
}

fn string_arg(d: &DefElem) -> Option<&str> {
    match &d.arg {
        Some(Node::String(s)) => Some(s),
        _ => None,
    }
}

impl Run<'_, '_> {
    /// The session's current catalogs.
    fn cat(&self) -> Arc<CatalogSnapshot> {
        self.ctx
            .session
            .catalog
            .borrow()
            .clone()
            .unwrap_or_else(|| Arc::new(self.ctx.catalog.clone_snapshot()))
    }

    fn set_cat(&self, c: CatalogSnapshot) {
        self.ctx.session.set_catalog(Arc::new(c));
    }

    fn cci(&self) -> Result<()> {
        self.ctx.xact.command_counter_increment()
    }

    fn role_name(&self, r: Oid) -> String {
        self.cat()
            .authid(r)
            .map_or(String::new(), |a| a.rolname.clone())
    }

    fn cx<'c>(&'c self, cat: &'c CatalogSnapshot) -> Cx<'c> {
        Cx {
            cat,
            sp: self.ctx.search_path,
            dt: self.ctx.dt,
            sql: self.sql,
            params: None,
            warnings: Default::default(),
            opened: Default::default(),
        }
    }

    fn owner_check(&self, e: &PgExtension) -> Result<()> {
        if crate::aclchk::owns(self.ctx, e.extowner) {
            Ok(())
        } else {
            Err(crate::aclchk::not_owner_error(
                ObjectType::Extension,
                &e.extname,
            ))
        }
    }

    // --- CREATE EXTENSION ---

    fn create(&mut self, stmt: &ast::CreateExtensionStmt) -> Result<()> {
        check_valid_extension_name(&stmt.extname)?;
        if self.cat().extension_by_name(&stmt.extname).is_some() {
            if stmt.if_not_exists {
                self.notices.push(report!(
                    Notice,
                    sqlstate::DUPLICATE_OBJECT,
                    "extension \"%s\" already exists, skipping",
                    stmt.extname.as_str()
                ));
                return Ok(());
            }
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "extension \"%s\" already exists",
                stmt.extname.as_str()
            ));
        }
        if self.ctx.session.creating_extension.get() != 0 {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "nested CREATE EXTENSION is not supported"
            ));
        }
        let (mut schema, mut version, mut cascade) = (None, None, None);
        for d in &stmt.options {
            let slot = match d.defname.as_str() {
                "schema" => &mut schema,
                "new_version" => &mut version,
                "cascade" => &mut cascade,
                n => {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "unrecognized option: %s", n
                    ));
                }
            };
            if slot.is_some() {
                return Err(
                    error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options")
                        .position(d.location.max(0) as u32 + 1),
                );
            }
            *slot = Some(d);
        }
        self.create_internal(
            &stmt.extname,
            schema.and_then(string_arg),
            version.and_then(string_arg),
            cascade.is_some(),
            &[],
            true,
        )?;
        Ok(())
    }

    /// `CreateExtensionInternal`.
    fn create_internal(
        &mut self,
        name: &str,
        schema_opt: Option<&str>,
        version_opt: Option<&str>,
        cascade: bool,
        parents: &[String],
        is_create: bool,
    ) -> Result<Oid> {
        let pcontrol = Control::read(&self.dirs, name)?;
        let version = match version_opt.or(pcontrol.default_version.as_deref()) {
            Some(v) => v.to_string(),
            None => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "version to install must be specified"
                ));
            }
        };
        check_valid_version_name(&version)?;
        // the script to start from, and the updates after it
        let (version, updates) = if pcontrol.script(None, &version).is_file() {
            (version, Vec::new())
        } else {
            let mut vs = Versions::read(&pcontrol);
            let target = vs.info(&version);
            match vs.install_path(target) {
                Some((start, path)) => (vs.0[start].name.clone(), path),
                None => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "extension \"%s\" has no installation script nor update path for version \"%s\"",
                        name,
                        version.as_str()
                    ));
                }
            }
        };
        let control = pcontrol.aux(&version)?;

        // the target schema
        let cat = self.cat();
        let mut schema_name = schema_opt.map(str::to_string);
        let mut schema_oid = 0;
        if let Some(s) = &schema_name {
            schema_oid = cat
                .namespace_by_name(s)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_SCHEMA,
                        "schema \"%s\" does not exist",
                        s.as_str()
                    )
                })?
                .oid;
        }
        if let Some(cs) = &control.schema {
            if schema_name.as_ref().is_some_and(|s| s != cs) && !cascade {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "extension \"%s\" must be installed in schema \"%s\"",
                    control.name.as_str(),
                    cs.as_str()
                ));
            }
            schema_name = Some(cs.clone());
            schema_oid = match cat.namespace_by_name(cs) {
                Some(n) => n.oid,
                None => {
                    let (id, snap) = cat.create_schema(self.ctx.xact, cs, self.ctx.role)?;
                    self.set_cat(snap);
                    self.cci()?;
                    id
                }
            };
        } else if schema_oid == 0 {
            let first = self
                .ctx
                .search_path
                .creation
                .and_then(|n| cat.namespace(n).map(|n| (n.oid, n.nspname.clone())));
            let Some((id, n)) = first else {
                return Err(error!(
                    sqlstate::UNDEFINED_SCHEMA,
                    "no schema has been selected to create in"
                ));
            };
            schema_oid = id;
            schema_name = Some(n);
        }
        let schema_name = schema_name.unwrap();

        // prerequisite extensions
        let mut required = Vec::new();
        let mut required_schemas = Vec::new();
        for req in &control.requires {
            let id = self.required_extension(req, name, schema_opt, cascade, parents, is_create)?;
            let cat = self.cat();
            let e = cat.extension_by_oid(id).unwrap();
            required_schemas.push(
                cat.namespace(e.extnamespace)
                    .map_or(String::new(), |n| n.nspname.clone()),
            );
            required.push(id);
        }

        let row = PgExtension {
            oid: 0,
            extname: control.name.clone(),
            extowner: self.ctx.role,
            extnamespace: schema_oid,
            extrelocatable: control.relocatable,
            extversion: version.clone(),
        };
        let (ext, snap) = self
            .cat()
            .extension_insert(self.ctx.xact, &row, &required)?;
        self.set_cat(snap);
        if let Some(c) = &control.comment {
            self.cat()
                .set_comment(self.ctx.xact, PG_EXTENSION, ext, 0, Some(c))?;
        }
        self.cci()?;
        self.execute_script(
            ext,
            &control,
            None,
            &version,
            &required,
            &required_schemas,
            &schema_name,
        )?;
        self.apply_updates(
            ext, &pcontrol, &version, &updates, schema_opt, cascade, is_create,
        )?;
        Ok(ext)
    }

    /// `get_required_extension`.
    fn required_extension(
        &mut self,
        req: &str,
        name: &str,
        orig_schema: Option<&str>,
        cascade: bool,
        parents: &[String],
        is_create: bool,
    ) -> Result<Oid> {
        if let Some(e) = self.cat().extension_by_name(req) {
            return Ok(e.oid);
        }
        if !cascade {
            let mut e = error!(
                sqlstate::UNDEFINED_OBJECT,
                "required extension \"%s\" is not installed", req
            );
            if is_create {
                e = e.hint(
                    "Use CREATE EXTENSION ... CASCADE to install required extensions too.",
                    args![],
                );
            }
            return Err(e);
        }
        check_valid_extension_name(req)?;
        if parents.iter().any(|p| p == req) {
            return Err(error!(
                sqlstate::INVALID_RECURSION,
                "cyclic dependency detected between extensions \"%s\" and \"%s\"", req, name
            ));
        }
        // (the session's queue, so an error after it still delivers it)
        self.ctx.session.notices.borrow_mut().push(report!(
            Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "installing required extension \"%s\"",
            req
        ));
        let mut ps = parents.to_vec();
        ps.push(name.to_string());
        self.create_internal(req, orig_schema, None, cascade, &ps, is_create)
    }

    /// `ApplyExtensionUpdates`: each step as an `ALTER EXTENSION UPDATE`.
    #[allow(clippy::too_many_arguments)]
    fn apply_updates(
        &mut self,
        ext: Oid,
        pcontrol: &Control,
        initial: &str,
        updates: &[String],
        orig_schema: Option<&str>,
        cascade: bool,
        is_create: bool,
    ) -> Result<()> {
        let mut old = initial.to_string();
        for v in updates {
            let control = pcontrol.aux(v)?;
            let cat = self.cat();
            let row = cat.extension_by_oid(ext).unwrap().clone();
            let schema_name = cat
                .namespace(row.extnamespace)
                .map_or(String::new(), |n| n.nspname.clone());
            let snap = cat.extension_set_version(self.ctx.xact, ext, v, control.relocatable)?;
            self.set_cat(snap);
            let mut required = Vec::new();
            let mut required_schemas = Vec::new();
            for req in &control.requires {
                let id = self.required_extension(
                    req,
                    &control.name,
                    orig_schema,
                    cascade,
                    &[],
                    is_create,
                )?;
                let cat = self.cat();
                let e = cat.extension_by_oid(id).unwrap();
                required_schemas.push(
                    cat.namespace(e.extnamespace)
                        .map_or(String::new(), |n| n.nspname.clone()),
                );
                required.push(id);
            }
            self.cat()
                .extension_set_requires(self.ctx.xact, ext, &required)?;
            self.cci()?;
            self.execute_script(
                ext,
                &control,
                Some(&old),
                v,
                &required,
                &required_schemas,
                &schema_name,
            )?;
            old = v.clone();
        }
        Ok(())
    }

    /// `execute_extension_script`.
    #[allow(clippy::too_many_arguments)]
    fn execute_script(
        &mut self,
        ext: Oid,
        control: &Control,
        from: Option<&str>,
        version: &str,
        _required: &[Oid],
        required_schemas: &[String],
        schema_name: &str,
    ) -> Result<()> {
        let ctx = self.ctx;
        let cat = self.cat();
        // superuser-ness
        let mut switch = false;
        if control.superuser && !ctx.superuser {
            let trusted = control.trusted
                && cat.object_aclcheck(1262, cat.db.oid, ctx.role, catalog::ACL_CREATE);
            if trusted {
                switch = true;
            } else if from.is_none() {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied to create extension \"%s\"",
                    control.name.as_str()
                )
                .hint(
                    if control.trusted {
                        "Must have CREATE privilege on current database to create this extension."
                    } else {
                        "Must be superuser to create this extension."
                    },
                    args![],
                ));
            } else {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied to update extension \"%s\"",
                    control.name.as_str()
                )
                .hint(
                    if control.trusted {
                        "Must have CREATE privilege on current database to update this extension."
                    } else {
                        "Must be superuser to update this extension."
                    },
                    args![],
                ));
            }
        }
        let file = control.script(from, version);
        let bytes = std::fs::read(&file).map_err(|e| {
            error!(
                sqlstate::UNDEFINED_FILE,
                "could not open extension script file \"%s\": %s",
                file.to_string_lossy().into_owned(),
                e.to_string()
            )
        })?;
        let mut text = String::from_utf8(bytes).map_err(|_| {
            error!(
                sqlstate::CHARACTER_NOT_IN_REPERTOIRE,
                "invalid byte sequence for encoding \"UTF8\""
            )
        })?;

        // lines beginning with \echo are reduced to empty
        text = text
            .split('\n')
            .map(|l| if l.starts_with("\\echo") { "" } else { l })
            .collect::<Vec<_>>()
            .join("\n");
        let q = |s: &str| guc::quote_identifier(s, false);
        if text.contains("@extowner@") {
            let user = self.role_name(ctx.role);
            text = text.replace("@extowner@", &q(&user));
            check_substitution_name(&user, None)?;
        }
        if !control.relocatable && text.contains("@extschema@") {
            text = text.replace("@extschema@", &q(schema_name));
            check_substitution_name(schema_name, Some(&control.name))?;
        }
        for (req, sch) in control.requires.iter().zip(required_schemas) {
            let tok = format!("@extschema:{req}@");
            if text.contains(&tok) {
                text = text.replace(&tok, &q(sch));
                check_substitution_name(sch, Some(req))?;
            }
        }
        if let Some(m) = &control.module_pathname {
            text = text.replace("MODULE_PATHNAME", m);
        }

        // client_min_messages >= warning, no function body checks, the
        // extension's schema first in the search path
        extension_search_path_element_check(schema_name)?;
        let mut path = q(schema_name);
        for r in required_schemas {
            extension_search_path_element_check(r)?;
            if r != "pg_catalog" {
                path.push_str(&format!(", {}", q(r)));
            }
        }
        path.push_str(", pg_temp");
        let level = {
            let mut g = ctx.guc.guc();
            let level = g.new_nest_level();
            let set = |g: &mut guc::Guc, n: &str, v: &str| {
                g.set(
                    n,
                    Some(v),
                    guc::Context::Userset,
                    guc::Source::Session,
                    guc::Action::Save,
                )
                .map(drop)
            };
            let cmm = g.get("client_min_messages").unwrap_or_default();
            if matches!(
                cmm.as_str(),
                "debug5" | "debug4" | "debug3" | "debug2" | "debug1" | "log" | "notice"
            ) {
                set(&mut g, "client_min_messages", "warning")?;
            }
            set(&mut g, "check_function_bodies", "off")?;
            set(&mut g, "search_path", &path)?;
            level
        };
        let (role, superuser) = if switch {
            (BOOTSTRAP_SUPERUSERID, true)
        } else {
            (ctx.role, ctx.superuser)
        };
        let before = self.cat().extension_baseline(ctx.xact)?;
        let nnotices = ctx.session.notices.borrow().len();
        ctx.session.creating_extension.set(ext);
        let r = self.run_statements(&text, &path, role, superuser, &file, &before);
        ctx.session.creating_extension.set(0);
        ctx.guc.guc().end_nest_level(r.is_ok(), level);
        {
            // client_min_messages = warning for the script's notices
            let mut n = ctx.session.notices.borrow_mut();
            let mut i = nnotices;
            while i < n.len() {
                if n[i].severity < errors::Severity::Warning {
                    n.remove(i);
                } else {
                    i += 1;
                }
            }
        }
        r?;
        self.cci()?;
        Ok(())
    }

    fn run_statements(
        &self,
        text: &str,
        path: &str,
        role: Oid,
        superuser: bool,
        file: &Path,
        before: &std::collections::HashSet<catalog::ObjAddr>,
    ) -> Result<()> {
        let ctx = self.ctx;
        let cat = self.cat();
        let sp: SearchPath = cat.search_path(path, role, ctx.session.temp_namespace(ctx.xact))?;
        let nctx = QueryCtx {
            xact: ctx.xact,
            snapshot: ctx.snapshot,
            xact_snapshot: ctx.xact_snapshot,
            read_only: ctx.read_only,
            role,
            superuser,
            catalog: ctx.catalog,
            search_path: &sp,
            output: ctx.output,
            cancel: ctx.cancel,
            guc: ctx.guc,
            session: ctx.session,
            dt: ctx.dt,
        };
        let spi = crate::spi::Spi::from_ctx(&nctx);
        let mut notices = Vec::new();
        let raws = parser::raw_parser_mode(
            text,
            parser::RawParseMode::Default,
            Default::default(),
            &mut notices,
        )
        .map_err(|e| script_error_context(e, text, None, file))?;
        for raw in raws {
            let start = raw.stmt_location.max(0) as usize;
            let end = if raw.stmt_len > 0 {
                start + raw.stmt_len as usize
            } else {
                text.len()
            };
            let stmt_text = &text[start..end.min(text.len())];
            if matches!(raw.stmt, Stmt::Transaction(_)) {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "transaction control statements are not allowed within an extension script"
                ));
            }
            let ext = ctx.session.creating_extension.get();
            let run = || -> Result<()> {
                let plan = spi.prepare(stmt_text, parser::RawParseMode::Default, None)?;
                spi.execute(&plan, &[], 0)?;
                // recordDependencyOnCurrentExtension, per statement
                self.cat().adopt_extension_members(ctx.xact, ext, before)?;
                self.cci()?;
                Ok(())
            };
            if let Err(e) = run() {
                return Err(script_error_context(
                    e,
                    text,
                    Some((start, stmt_text.len())),
                    file,
                ));
            }
        }
        Ok(())
    }

    // --- ALTER EXTENSION ---

    fn alter(&mut self, stmt: &ast::AlterExtensionStmt) -> Result<()> {
        if self.ctx.session.creating_extension.get() != 0 {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "nested ALTER EXTENSION is not supported"
            ));
        }
        let cat = self.cat();
        let ext = cat
            .extension_by_name(&stmt.extname)
            .ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "extension \"%s\" does not exist",
                    stmt.extname.as_str()
                )
            })?
            .clone();
        self.owner_check(&ext)?;
        let control = Control::read(&self.dirs, &stmt.extname)?;
        let mut newv: Option<&DefElem> = None;
        for d in &stmt.options {
            if d.defname != "new_version" {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unrecognized option: %s",
                    d.defname.as_str()
                ));
            }
            if newv.is_some() {
                return Err(
                    error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options")
                        .position(d.location.max(0) as u32 + 1),
                );
            }
            newv = Some(d);
        }
        let version = match newv
            .and_then(string_arg)
            .or(control.default_version.as_deref())
        {
            Some(v) => v.to_string(),
            None => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "version to install must be specified"
                ));
            }
        };
        check_valid_version_name(&version)?;
        if ext.extversion == version {
            self.notices.push(report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "version \"%s\" of extension \"%s\" is already installed",
                version.as_str(),
                stmt.extname.as_str()
            ));
            return Ok(());
        }
        let mut vs = Versions::read(&control);
        let (a, b) = (vs.info(&ext.extversion), vs.info(&version));
        let path = vs.update_path(a, b, false).ok_or_else(|| {
            error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "extension \"%s\" has no update path from version \"%s\" to version \"%s\"",
                control.name.as_str(),
                ext.extversion.as_str(),
                version.as_str()
            )
        })?;
        self.apply_updates(
            ext.oid,
            &control,
            &ext.extversion,
            &path,
            None,
            false,
            false,
        )
    }

    /// `ALTER EXTENSION ... ADD / DROP object`.
    fn contents(&mut self, stmt: &ast::AlterExtensionContentsStmt) -> Result<()> {
        use ObjectType as O;
        if matches!(
            stmt.objtype,
            O::Database
                | O::Extension
                | O::Index
                | O::Publication
                | O::Role
                | O::StatisticExt
                | O::Subscription
                | O::Tablespace
        ) {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "cannot add an object of this type to an extension"
            ));
        }
        let cat = self.cat();
        let ext = cat
            .extension_by_name(&stmt.extname)
            .ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "extension \"%s\" does not exist",
                    stmt.extname.as_str()
                )
            })?
            .clone();
        self.owner_check(&ext)?;
        let cs = ast::CommentStmt {
            objtype: stmt.objtype,
            object: stmt.object.clone(),
            comment: None,
        };
        let addr = {
            let cx = self.cx(&cat);
            crate::comment::resolve(&cx, self.ctx, &cs)?
        };
        self.contents_recurse(stmt, &ext, addr)
    }

    fn contents_recurse(
        &mut self,
        stmt: &ast::AlterExtensionContentsStmt,
        ext: &PgExtension,
        obj: catalog::ObjAddr,
    ) -> Result<()> {
        let cat = self.cat();
        let x = self.ctx.xact;
        let old = cat.extension_of_object(x, obj)?;
        if stmt.action > 0 {
            if let Some(o) = old {
                let cx = self.cx(&cat);
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "%s is already a member of extension \"%s\"",
                    Arg::Msg(describe(&cx, obj)),
                    cat.extension_by_oid(o).map_or("", |e| e.extname.as_str())
                ));
            }
            if obj.0 == PG_NAMESPACE && obj.1 == ext.extnamespace {
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "cannot add schema \"%s\" to extension \"%s\" because the schema contains the extension",
                    cat.namespace(obj.1).map_or("", |n| n.nspname.as_str()),
                    stmt.extname.as_str()
                ));
            }
            cat.extension_add_member(x, ext.oid, obj)?;
            cat.ext_obj_init_priv(x, obj, false)?;
        } else {
            if old != Some(ext.oid) {
                let cx = self.cx(&cat);
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "%s is not a member of extension \"%s\"",
                    Arg::Msg(describe(&cx, obj)),
                    stmt.extname.as_str()
                ));
            }
            cat.extension_drop_member(x, ext.oid, obj)?;
            cat.ext_obj_init_priv(x, obj, true)?;
        }
        // the array type of a base type, the rowtype of a table
        if obj.0 == 1247
            && let Some(t) = cat.typ(obj.1)
            && t.typarray != 0
        {
            self.contents_recurse(stmt, ext, (1247, t.typarray, 0))?;
        }
        // the multirange type of a range type
        if obj.0 == 1247
            && let Some(r) = cat.range(obj.1)
        {
            self.contents_recurse(stmt, ext, (1247, r.rngmultitypid, 0))?;
        }
        if obj.0 == 1259
            && let Some(t) = cat.rel(obj.1).map(|r| r.reltype).filter(|&t| t != 0)
        {
            self.contents_recurse(stmt, ext, (1247, t, 0))?;
        }
        Ok(())
    }

    /// `ALTER EXTENSION name SET SCHEMA` (`AlterExtensionNamespace`).
    fn set_schema(&mut self, stmt: &ast::AlterObjectSchemaStmt) -> Result<()> {
        let name = match &stmt.object {
            Some(Node::String(s)) => s.clone(),
            Some(Node::List(l)) if l.len() == 1 => match &l[0] {
                Node::String(s) => s.clone(),
                _ => return Err(crate::analyze::not_supported("this ALTER")),
            },
            _ => return Err(crate::analyze::not_supported("this ALTER")),
        };
        let ctx = self.ctx;
        let cat = self.cat();
        let ext = cat
            .extension_by_name(&name)
            .ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "extension \"%s\" does not exist",
                    name.as_str()
                )
            })?
            .clone();
        let new = cat
            .lookup_explicit_namespace(ctx.search_path, &stmt.newschema, false)?
            .unwrap();
        self.owner_check(&ext)?;
        crate::opcmds::check_schema_create(&cat, ctx, new)?;
        let x = ctx.xact;
        if cat.extension_of_object(x, (PG_NAMESPACE, new, 0))? == Some(ext.oid) {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot move extension \"%s\" into schema \"%s\" because the extension contains the schema",
                name.as_str(),
                stmt.newschema.as_str()
            ));
        }
        let old = ext.extnamespace;
        if old == new {
            return Ok(());
        }
        if !ext.extrelocatable {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "extension \"%s\" does not support SET SCHEMA",
                name.as_str()
            ));
        }
        // extensions that asked for no relocation of this one
        for (dep, refd, ty) in cat.all_deps(x)? {
            if ty == b'n' && dep.0 == PG_EXTENSION && refd == (PG_EXTENSION, ext.oid, 0) {
                let Some(dn) = cat.extension_by_oid(dep.1).map(|e| e.extname.clone()) else {
                    continue;
                };
                if Control::read(&self.dirs, &dn)?.no_relocate.contains(&name) {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot SET SCHEMA of extension \"%s\" because other extensions prevent it",
                        name.as_str()
                    )
                    .detail(
                        "Extension \"%s\" requests no relocation of extension \"%s\".",
                        args![dn.as_str(), name.as_str()],
                    ));
                }
            }
        }
        let mut snap = cat.clone();
        for m in cat.extension_members(x, ext.oid)? {
            let (class, id, _) = m;
            // the namespace the member lives in; None: not schema-qualified
            // or a dependent object (array type, index, TOAST table, sequence
            // that moves with its table)
            let cur = snap.clone();
            let ns = match class {
                PG_PROC => cur.proc(id).map(|p| p.pronamespace),
                PG_TYPE => cur
                    .typ(id)
                    .filter(|t| t.typelem == 0 || t.typlen != -1 || t.typcategory != b'A')
                    .filter(|t| {
                        t.typtype != b'c' || cur.rel(t.typrelid).is_none_or(|r| r.relkind == b'c')
                    })
                    .map(|t| t.typnamespace),
                PG_CLASS => cur
                    .rel(id)
                    .filter(|r| !matches!(r.relkind, b'i' | b'I' | b't'))
                    .map(|r| r.relnamespace),
                _ => crate::opcmds::member_namespace(&cur, class, id),
            };
            // None: not in a schema, or moved along with another member
            let Some(ns) = ns.filter(|&n| n != new) else {
                continue;
            };
            if ns != old {
                let cx = self.cx(&cur);
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "extension \"%s\" does not support SET SCHEMA",
                    name.as_str()
                )
                .detail(
                    "%s is not in the extension's schema \"%s\".",
                    args![
                        Arg::Msg(describe(&cx, m)),
                        cur.namespace(old).map_or("", |n| n.nspname.as_str())
                    ],
                ));
            }
            let cx = self.cx(&cur);
            snap = Arc::new(match class {
                PG_PROC => {
                    let p = cur.proc(id).unwrap();
                    crate::funccmds::check_no_conflict(&cx, &p.proname, &p.proargtypes, new)?;
                    cur.alter_proc(
                        x,
                        id,
                        &vec![("pronamespace", Some(types::Datum::from_oid(new)))],
                    )?
                }
                PG_TYPE => cur.set_type_namespace(x, id, new)?,
                PG_CLASS => cur.set_namespace(x, id, new)?,
                _ => crate::opcmds::move_member(&cur, x, class, id, new)?,
            });
            x.command_counter_increment()?;
        }
        let snap = snap.extension_set_schema(x, ext.oid, new)?;
        self.set_cat(snap);
        x.command_counter_increment()?;
        Ok(())
    }

    // --- DROP EXTENSION ---

    fn drop(&mut self, stmt: &ast::DropStmt) -> Result<()> {
        let mut roots = Vec::new();
        for o in &stmt.objects {
            let name = match o {
                Node::String(s) => s.clone(),
                Node::List(l) if l.len() == 1 => match &l[0] {
                    Node::String(s) => s.clone(),
                    _ => return Err(crate::analyze::not_supported("this DROP target")),
                },
                _ => return Err(crate::analyze::not_supported("this DROP target")),
            };
            let cat = self.cat();
            let Some(e) = cat.extension_by_name(&name) else {
                if stmt.missing_ok {
                    self.notices.push(report!(
                        Notice,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "extension \"%s\" does not exist, skipping",
                        name.as_str()
                    ));
                    continue;
                }
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "extension \"%s\" does not exist",
                    name.as_str()
                ));
            };
            self.owner_check(e)?;
            roots.push((PG_EXTENSION, e.oid, 0));
        }
        if roots.is_empty() {
            return Ok(());
        }
        let cat = self.cat();
        let ctx = self.ctx;
        let cx = Cx {
            cat: &cat,
            sp: ctx.search_path,
            dt: ctx.dt,
            sql: self.sql,
            params: None,
            warnings: Default::default(),
            opened: Default::default(),
        };
        let snap = crate::typecmds::perform_deletion(
            &cx,
            ctx,
            &roots,
            stmt.behavior == ast::DropBehavior::Cascade,
            &mut self.notices,
        )?;
        self.set_cat(snap);
        Ok(())
    }
}

/// `ExecAlterObjectDependsStmt`: `ALTER thing [NO] DEPENDS ON EXTENSION`.
fn depends(sql: &str, a: &ast::AlterObjectDependsStmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    use ObjectType as O;
    let tag = match a.object_type {
        O::Function => "ALTER FUNCTION",
        O::Procedure => "ALTER PROCEDURE",
        O::Routine => "ALTER ROUTINE",
        O::Trigger => "ALTER TRIGGER",
        O::Matview => "ALTER MATERIALIZED VIEW",
        _ => "ALTER INDEX",
    };
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", tag
        ));
    }
    // get_object_address_rv: the relation's name parts, then the object's
    let object = match &a.relation {
        Some(rv) => {
            let mut l: Vec<Node> = [&rv.catalogname, &rv.schemaname]
                .into_iter()
                .flatten()
                .chain([&rv.relname])
                .map(|s| Node::String(s.clone()))
                .collect();
            if let Some(Node::List(o)) = &a.object {
                l.extend(o.iter().cloned());
            }
            Node::List(l)
        }
        None => a.object.clone().unwrap_or(Node::List(Vec::new())),
    };
    let cat = ctx.catalog;
    let cx = Cx {
        cat,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    // resolves the object and checks ownership (check_object_ownership)
    let cs = ast::CommentStmt {
        objtype: a.object_type,
        object,
        comment: None,
    };
    let addr = crate::comment::resolve(&cx, ctx, &cs)?;
    let ext = cat.extension_by_name(&a.extname).ok_or_else(|| {
        error!(
            sqlstate::UNDEFINED_OBJECT,
            "extension \"%s\" does not exist",
            a.extname.as_str()
        )
    })?;
    cat.set_auto_extension_dep(ctx.xact, addr, ext.oid, a.remove)?;
    Ok(UtilityResult {
        tag: tag.into(),
        catalog: None,
        notices: Vec::new(),
        rows: None,
    })
}

// --- the SQL-callable functions ---

type Row = Vec<Option<types::Datum>>;

fn text_d(s: &str) -> Option<types::Datum> {
    Some(types::Datum::from_bytes(s.as_bytes()))
}

fn name_d(s: &str) -> Option<types::Datum> {
    Some(types::Datum::from_bytes(types::namein(s)))
}

/// The names of the extensions with a control file in `dir`, sorted.
fn control_names(dirs: &[Loc]) -> Vec<(String, usize)> {
    // (name, index of the first directory having it)
    let mut v: Vec<(String, usize)> = Vec::new();
    for (i, (_, dir)) in dirs.iter().enumerate() {
        let mut here: Vec<String> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter_map(|f| f.strip_suffix(".control").map(str::to_string))
            .filter(|n| !n.contains("--"))
            .collect();
        here.sort();
        for n in here {
            if !v.iter().any(|(m, _)| *m == n) {
                v.push((n, i));
            }
        }
    }
    v.sort();
    v
}

/// The `location` column: the macro, else the directory.
fn location_d(l: &Loc) -> Option<types::Datum> {
    match &l.0 {
        Some(m) => text_d(m),
        None => text_d(&l.1.to_string_lossy()),
    }
}

/// `pg_available_extensions()`: (name, default_version, comment).
pub(crate) fn available_extensions(dirs: &[Loc]) -> Result<Vec<Row>> {
    let mut out = Vec::new();
    for (n, i) in control_names(dirs) {
        let c = Control::read(&dirs[i..=i], &n)?;
        out.push(vec![
            name_d(&n),
            c.default_version.as_deref().and_then(text_d),
            location_d(&dirs[i]),
            c.comment.as_deref().and_then(text_d),
        ]);
    }
    Ok(out)
}

/// `pg_available_extension_versions()`: (name, version, superuser, trusted,
/// relocatable, schema, requires, comment), one row per installable version.
pub(crate) fn available_extension_versions(dirs: &[Loc]) -> Result<Vec<Row>> {
    let mut out = Vec::new();
    for (n, di) in control_names(dirs) {
        let p = Control::read(&dirs[di..=di], &n)?;
        let vs = Versions::read(&p);
        // the versions that can be installed, directly or by updating
        for (i, v) in vs.0.iter().enumerate() {
            if !v.installable && vs.install_path(i).is_none() {
                continue;
            }
            let c = p.aux(&v.name)?;
            let requires = (!c.requires.is_empty()).then(|| {
                let e: Vec<types::Datum> = c
                    .requires
                    .iter()
                    .map(|r| types::Datum::from_bytes(types::namein(r)))
                    .collect();
                catalog::make_array(19, 1, &e, 64, b'c')
            });
            out.push(vec![
                name_d(&n),
                text_d(&v.name),
                Some(types::Datum::from_bool(c.superuser)),
                Some(types::Datum::from_bool(c.trusted)),
                Some(types::Datum::from_bool(c.relocatable)),
                c.schema.as_deref().and_then(name_d),
                requires,
                location_d(&dirs[di]),
                c.comment.as_deref().and_then(text_d),
            ]);
        }
    }
    Ok(out)
}

/// `pg_extension_update_paths(name)`: (source, target, path).
pub(crate) fn extension_update_paths(dirs: &[Loc], name: &str) -> Result<Vec<Row>> {
    let c = Control::read(dirs, name)?;
    let vs = Versions::read(&c);
    let mut out = Vec::new();
    for (i, a) in vs.0.iter().enumerate() {
        for (j, b) in vs.0.iter().enumerate() {
            if i == j {
                continue;
            }
            let path = vs.update_path(i, j, false).map(|p| {
                let mut s = a.name.clone();
                for v in p {
                    s.push_str("--");
                    s.push_str(&v);
                }
                s
            });
            out.push(vec![
                text_d(&a.name),
                text_d(&b.name),
                path.as_deref().and_then(text_d),
            ]);
        }
    }
    Ok(out)
}

/// `pg_extension_config_dump(table, condition)`.
pub(crate) fn config_dump(
    cat: &CatalogSnapshot,
    env: &crate::exec::typeio::Env,
    table: Oid,
    condition: Option<&str>,
) -> Result<()> {
    let ext = env.session.creating_extension.get();
    if ext == 0 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "pg_extension_config_dump() can only be called from an SQL script executed by CREATE EXTENSION"
        ));
    }
    if cat.rel(table).is_none() {
        return Err(error!(
            sqlstate::UNDEFINED_TABLE,
            "relation with OID %u does not exist", table
        ));
    }
    if cat.extension_of_object(env.xact, (1259, table, 0))? != Some(ext) {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "table \"%s\" is not a member of the extension being created",
            cat.rel(table).map_or("", |r| r.relname.as_str())
        ));
    }
    cat.extension_config_dump(env.xact, ext, table, condition)
}

/// `extension_file_exists`: a control file of that name is on the path.
pub(crate) fn file_exists(g: &guc::Guc, name: &str) -> bool {
    dirs_of(g)
        .iter()
        .any(|(_, d)| d.join(format!("{name}.control")).is_file())
}

/// The share directory's `extension` directory for a session's settings.
pub(crate) fn dir_of(g: &guc::Guc) -> PathBuf {
    extension_dir_from(g.share_dir().map(Path::to_path_buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(installable: &[&str], edges: &[(&str, &str)]) -> Versions {
        let mut v = Versions(Vec::new());
        for i in installable {
            let n = v.info(i);
            v.0[n].installable = true;
        }
        for (a, b) in edges {
            let (i, j) = (v.info(a), v.info(b));
            v.0[i].reachable.push(j);
        }
        v
    }

    #[test]
    fn update_and_install_paths() {
        // citext: install 1.4, then 1.4 -> 1.5 -> ...; 1.0 -> 1.1 -> ... -> 1.4
        let mut v = graph(
            &["1.4"],
            &[
                ("1.0", "1.1"),
                ("1.1", "1.2"),
                ("1.2", "1.3"),
                ("1.3", "1.4"),
                ("1.4", "1.5"),
                ("1.5", "1.6"),
            ],
        );
        let (a, b) = (v.info("1.0"), v.info("1.6"));
        assert_eq!(
            v.update_path(a, b, false).unwrap().join(","),
            "1.1,1.2,1.3,1.4,1.5,1.6"
        );
        let t = v.info("1.6");
        let (start, path) = v.install_path(t).unwrap();
        assert_eq!(v.0[start].name, "1.4");
        assert_eq!(path, ["1.5", "1.6"]);
        // 1.0 can't be installed: nothing leads to it
        let z = v.info("1.0");
        assert!(v.install_path(z).is_none());
        assert!(check_valid_extension_name("a--b").is_err());
        assert!(check_valid_version_name("1.0").is_ok());
    }
}
