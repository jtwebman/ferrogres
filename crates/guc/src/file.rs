//! `postgresql.conf` and `postgresql.auto.conf`: the lexer and parser of
//! `guc-file.l`, include handling from `conffiles.c`, and
//! `ProcessConfigFileInternal` / `SelectConfigFiles` from guc.c.

use crate::hooks::canonicalize_path;
use crate::{Action, Context, Guc, SetResult, Source, valid_custom_name};
use errors::{PgError, Severity, SqlState, args, report, sqlstate};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

const MAX_DEPTH: u32 = 10;

/// A row of `pg_file_settings`.
#[derive(Clone, Debug, PartialEq)]
pub struct FileSetting {
    pub file: Option<String>,
    pub line: Option<u32>,
    pub name: Option<String>,
    pub setting: Option<String>,
    pub applied: bool,
    pub error: Option<String>,
}

/// One `name = value` line.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigItem {
    pub name: String,
    pub value: String,
    pub file: String,
    pub line: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tok {
    Id,
    QualifiedId,
    String,
    UnquotedString,
    Integer,
    Real,
    Equals,
    Eol,
    Error,
    Eof,
}

struct Lexer<'a> {
    b: &'a [u8],
    i: usize,
    line: u32,
    text: &'a [u8],
}

fn letter(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c >= 0x80
}

fn letter_or_digit(c: u8) -> bool {
    letter(c) || c.is_ascii_digit()
}

impl<'a> Lexer<'a> {
    fn count(&self, mut j: usize, f: impl Fn(u8) -> bool) -> usize {
        while j < self.b.len() && f(self.b[j]) {
            j += 1;
        }
        j
    }

    fn id_end(&self, j: usize) -> Option<usize> {
        (j < self.b.len() && letter(self.b[j])).then(|| self.count(j + 1, letter_or_digit))
    }

    /// End of `'([^'\\\n]|\\.|'')*'` starting at `j` (longest match).
    fn string_end(&self, j: usize) -> Option<usize> {
        let b = self.b;
        if b.get(j) != Some(&b'\'') {
            return None;
        }
        let mut k = j + 1;
        let mut best = None;
        while k < b.len() {
            match b[k] {
                b'\'' => {
                    best = Some(k + 1);
                    if b.get(k + 1) == Some(&b'\'') {
                        k += 2;
                    } else {
                        break;
                    }
                }
                b'\\' if k + 1 < b.len() && b[k + 1] != b'\n' => k += 2,
                b'\\' | b'\n' => break,
                _ => k += 1,
            }
        }
        best
    }

    fn sign(&self, j: usize) -> usize {
        j + matches!(self.b.get(j), Some(b'-' | b'+')) as usize
    }

    fn integer_end(&self, j: usize) -> Option<usize> {
        let j = self.sign(j);
        let dec = self.count(j, |c| c.is_ascii_digit());
        let hex = (self.b.get(j) == Some(&b'0') && self.b.get(j + 1) == Some(&b'x'))
            .then(|| self.count(j + 2, |c| c.is_ascii_hexdigit()))
            .filter(|&e| e > j + 2);
        let a = (dec > j).then(|| self.count(dec, |c| c.is_ascii_alphabetic()));
        let h = hex.map(|e| self.count(e, |c| c.is_ascii_alphabetic()));
        a.max(h)
    }

    fn real_end(&self, j: usize) -> Option<usize> {
        let j = self.count(self.sign(j), |c| c.is_ascii_digit());
        if self.b.get(j) != Some(&b'.') {
            return None;
        }
        let j = self.count(j + 1, |c| c.is_ascii_digit());
        if matches!(self.b.get(j), Some(b'e' | b'E')) {
            let k = self.sign(j + 1);
            let e = self.count(k, |c| c.is_ascii_digit());
            if e > k {
                return Some(e);
            }
        }
        Some(j)
    }

    fn next(&mut self) -> Tok {
        let b = self.b;
        loop {
            let i = self.i;
            if i >= b.len() {
                self.text = &[];
                return Tok::Eof;
            }
            match b[i] {
                b'\n' => {
                    self.i += 1;
                    self.line += 1;
                    self.text = &b[i..i + 1];
                    return Tok::Eol;
                }
                b' ' | b'\t' | b'\r' => {
                    self.i += 1;
                    continue;
                }
                b'#' => {
                    self.i = self.count(i, |c| c != b'\n');
                    continue;
                }
                _ => {}
            }
            let id = self.id_end(i);
            let qid = id
                .filter(|&e| b.get(e) == Some(&b'.'))
                .and_then(|e| self.id_end(e + 1));
            let unq = (letter(b[i]))
                .then(|| self.count(i + 1, |c| letter_or_digit(c) || b"-._:/".contains(&c)));
            // Longest match wins; ties go to the earlier rule.
            let cands = [
                (id, Tok::Id),
                (qid, Tok::QualifiedId),
                (self.string_end(i), Tok::String),
                (unq, Tok::UnquotedString),
                (self.integer_end(i), Tok::Integer),
                (self.real_end(i), Tok::Real),
                ((b[i] == b'=').then_some(i + 1), Tok::Equals),
            ];
            let mut best = (i, Tok::Error);
            for (end, t) in cands {
                if let Some(e) = end
                    && e > best.0
                {
                    best = (e, t);
                }
            }
            if best.1 == Tok::Error {
                best.0 = i + 1;
            }
            self.i = best.0;
            self.text = &b[i..best.0];
            return best.1;
        }
    }
}

/// `DeescapeQuotedString`: strip the quotes, collapse `''` and backslash
/// escapes (`\b \f \n \r \t`, octal, anything else literally).
pub fn deescape_quoted_string(s: &[u8]) -> Vec<u8> {
    let s = &s[1..s.len() - 1];
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if c == b'\\' && i + 1 < s.len() {
            i += 1;
            out.push(match s[i] {
                b'b' => 8,
                b'f' => 12,
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'0'..=b'7' => {
                    let mut v = 0u32;
                    let mut k = 0;
                    while k < 3 && i + k < s.len() && (b'0'..=b'7').contains(&s[i + k]) {
                        v = (v << 3) + (s[i + k] - b'0') as u32;
                        k += 1;
                    }
                    i += k - 1;
                    v as u8
                }
                c => c,
            });
        } else if c == b'\'' && s.get(i + 1) == Some(&b'\'') {
            out.push(b'\'');
            i += 1;
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

/// `errcode_for_file_access`.
fn file_errcode(e: &io::Error) -> SqlState {
    use io::ErrorKind::*;
    match e.kind() {
        PermissionDenied | ReadOnlyFilesystem => sqlstate::INSUFFICIENT_PRIVILEGE,
        NotFound => sqlstate::UNDEFINED_FILE,
        AlreadyExists => sqlstate::DUPLICATE_FILE,
        NotADirectory | IsADirectory | DirectoryNotEmpty | InvalidFilename => {
            sqlstate::WRONG_OBJECT_TYPE
        }
        StorageFull => sqlstate::DISK_FULL,
        _ => sqlstate::INTERNAL_ERROR,
    }
}

/// `strerror` text for `%m`.
fn strerror(e: &io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error ") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

fn log(code: SqlState, id: &'static str, a: Vec<errors::Arg>) -> PgError {
    PgError::new(Severity::Log, code, id, a)
}

/// `AbsoluteConfigLocation`: relative to the including file's directory,
/// or to the data directory.
pub fn absolute_location(loc: &str, calling: Option<&str>, data_dir: Option<&Path>) -> String {
    if loc.starts_with('/') {
        return loc.to_string();
    }
    let base = match calling {
        Some(c) => Path::new(c).parent().unwrap_or(Path::new("")).to_path_buf(),
        None => data_dir.map(Path::to_path_buf).unwrap_or_default(),
    };
    canonicalize_path(&base.join(loc).to_string_lossy())
}

struct Parse<'a> {
    data_dir: Option<&'a Path>,
    items: Vec<ConfigItem>,
    msgs: Vec<PgError>,
}

impl Parse<'_> {
    /// `ParseConfigFile`.
    fn file(&mut self, path: &str, strict: bool, calling: Option<&str>, depth: u32) -> bool {
        if path.bytes().all(|c| b" \t\r\n".contains(&c)) {
            self.msgs.push(log(
                sqlstate::INVALID_PARAMETER_VALUE,
                "empty configuration file name: \"%s\"",
                args![path],
            ));
            return false;
        }
        if depth > MAX_DEPTH {
            self.msgs.push(log(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "could not open configuration file \"%s\": maximum nesting depth exceeded",
                args![path],
            ));
            return false;
        }
        let abs = absolute_location(path, calling, self.data_dir);
        if calling == Some(abs.as_str()) {
            self.msgs.push(log(
                sqlstate::INVALID_PARAMETER_VALUE,
                "configuration file recursion in \"%s\"",
                args![abs],
            ));
            return false;
        }
        match std::fs::read(&abs) {
            Ok(text) => self.parse(&text, &abs, depth),
            Err(e) if strict => {
                self.msgs.push(log(
                    file_errcode(&e),
                    "could not open configuration file \"%s\": %m",
                    args![abs.as_str(), strerror(&e)],
                ));
                false
            }
            Err(_) => {
                self.msgs.push(log(
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "skipping missing configuration file \"%s\"",
                    args![abs],
                ));
                true
            }
        }
    }

    /// `ParseConfigDirectory` / `GetConfFilesInDir`.
    fn dir(&mut self, dir: &str, calling: &str, depth: u32) -> bool {
        if dir.bytes().all(|c| b" \t\r\n".contains(&c)) {
            self.msgs.push(log(
                sqlstate::INVALID_PARAMETER_VALUE,
                "empty configuration directory name: \"%s\"",
                args![dir],
            ));
            return false;
        }
        let abs = absolute_location(dir, Some(calling), self.data_dir);
        let rd = match std::fs::read_dir(&abs) {
            Ok(rd) => rd,
            Err(e) => {
                self.msgs.push(log(
                    file_errcode(&e),
                    "could not open configuration directory \"%s\": %m",
                    args![abs.as_str(), strerror(&e)],
                ));
                return false;
            }
        };
        let mut files: Vec<String> = rd
            .flatten()
            .filter(|de| {
                let n = de.file_name();
                let n = n.to_string_lossy();
                n.len() >= 6 && !n.starts_with('.') && n.ends_with(".conf") && !de.path().is_dir()
            })
            .map(|de| canonicalize_path(&de.path().to_string_lossy()))
            .collect();
        files.sort();
        files
            .iter()
            .all(|f| self.file(f, true, Some(calling), depth))
    }

    /// `ParseConfigFp`.
    fn parse(&mut self, text: &[u8], file: &str, depth: u32) -> bool {
        let mut lx = Lexer {
            b: text,
            i: 0,
            line: 1,
            text: &[],
        };
        let s = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        let mut ok = true;
        let mut errors = 0;
        loop {
            let mut tok = lx.next();
            let line: Result<Tok, Tok> = (|| {
                if tok == Tok::Eof {
                    return Ok(Tok::Eof);
                }
                if tok == Tok::Eol {
                    return Ok(Tok::Eol);
                }
                if tok != Tok::Id && tok != Tok::QualifiedId {
                    return Err(tok);
                }
                let name = s(lx.text);
                tok = lx.next();
                if tok == Tok::Equals {
                    tok = lx.next();
                }
                let value = match tok {
                    Tok::String => s(&deescape_quoted_string(lx.text)),
                    Tok::Id | Tok::Integer | Tok::Real | Tok::UnquotedString => s(lx.text),
                    t => return Err(t),
                };
                tok = lx.next();
                if tok != Tok::Eol {
                    if tok != Tok::Eof {
                        return Err(tok);
                    }
                    lx.line += 1;
                }
                let line = lx.line - 1;
                if name.eq_ignore_ascii_case("include_dir") {
                    if !self.dir(&value, file, depth + 1) {
                        ok = false;
                    }
                } else if name.eq_ignore_ascii_case("include_if_exists") {
                    if !self.file(&value, false, Some(file), depth + 1) {
                        ok = false;
                    }
                } else if name.eq_ignore_ascii_case("include") {
                    if !self.file(&value, true, Some(file), depth + 1) {
                        ok = false;
                    }
                } else {
                    self.items.push(ConfigItem {
                        name,
                        value,
                        file: file.to_string(),
                        line,
                    });
                }
                Ok(tok)
            })();
            match line {
                Ok(Tok::Eof) => break,
                Ok(_) => continue,
                Err(t) => {
                    if t == Tok::Eol || t == Tok::Eof {
                        self.msgs.push(log(
                            sqlstate::SYNTAX_ERROR,
                            "syntax error in file \"%s\" line %u, near end of line",
                            args![file, lx.line - 1],
                        ));
                    } else {
                        self.msgs.push(log(
                            sqlstate::SYNTAX_ERROR,
                            "syntax error in file \"%s\" line %u, near token \"%s\"",
                            args![file, lx.line, s(lx.text)],
                        ));
                    }
                    ok = false;
                    errors += 1;
                    if errors >= 100 {
                        self.msgs.push(log(
                            sqlstate::PROGRAM_LIMIT_EXCEEDED,
                            "too many syntax errors found, abandoning file \"%s\"",
                            args![file],
                        ));
                        break;
                    }
                    let mut t = t;
                    while t != Tok::Eol && t != Tok::Eof {
                        t = lx.next();
                    }
                    if t == Tok::Eof {
                        break;
                    }
                }
            }
        }
        ok
    }
}

/// Parse one config file and its includes: the `name = value` items, the
/// LOG-level reports, and whether it parsed cleanly. A relative `path` (and
/// a relative top-level include) is taken relative to `data_dir`.
pub fn parse_config_file(
    path: &str,
    strict: bool,
    data_dir: Option<&Path>,
) -> (Vec<ConfigItem>, Vec<PgError>, bool) {
    let mut p = Parse {
        data_dir,
        items: Vec::new(),
        msgs: Vec::new(),
    };
    let ok = p.file(path, strict, None, 0);
    (p.items, p.msgs, ok)
}

/// `make_absolute_path`.
fn make_absolute(p: &Path) -> String {
    let p = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    canonicalize_path(&p.to_string_lossy())
}

impl Guc {
    /// `AlterSystemSetConfigFile`: set (`value`), remove (`None`) or, with
    /// `name: None`, remove every entry of `postgresql.auto.conf`.
    // ponytail: superusers only (pg_parameter_acl ALTER SYSTEM grants aren't consulted);
    // no AutoFileLock, two concurrent ALTER SYSTEMs can lose one's change
    // (each write is still atomic by rename).
    pub fn alter_system(
        &mut self,
        name: Option<&str>,
        value: Option<&str>,
        superuser: bool,
        // `pg_parameter_aclcheck(name, GetUserId(), ACL_ALTER_SYSTEM)`
        granted: &dyn Fn(&str) -> bool,
    ) -> Result<(), PgError> {
        // matches src/backend/utils/misc/guc.c AlterSystemSetConfigFile
        if !self.bool("allow_alter_system") {
            return Err(errors::error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "ALTER SYSTEM is not allowed in this environment"
            ));
        }
        if !superuser {
            match name {
                None => {
                    return Err(errors::error!(
                        sqlstate::INSUFFICIENT_PRIVILEGE,
                        "permission denied to perform ALTER SYSTEM RESET ALL"
                    ));
                }
                Some(n) if !granted(&crate::name_for_parameter_acl(n)) => {
                    return Err(errors::error!(
                        sqlstate::INSUFFICIENT_PRIVILEGE,
                        "permission denied to set parameter \"%s\"",
                        n
                    ));
                }
                Some(_) => {}
            }
        }
        if let Some(name) = name {
            match self.find_option(name, false, true, Severity::Debug5)? {
                Some(id) => {
                    let def = self.def(id);
                    let banned = crate::GUC_DISALLOW_IN_FILE | crate::GUC_DISALLOW_IN_AUTO_FILE;
                    if def.context == Context::Internal || def.flags & banned != 0 {
                        return Err(errors::error!(
                            sqlstate::CANT_CHANGE_RUNTIME_PARAM,
                            "parameter \"%s\" cannot be changed",
                            name
                        ));
                    }
                    if let Some(v) = value {
                        match self.parse_and_validate(id, v, Source::File, Severity::Error)? {
                            Some(crate::Val::Enum(e)) if name == "password_encryption" => {
                                crate::hooks::classical(self, e).map_err(|h| h.into_error())?
                            }
                            Some(_) => {}
                            None => {
                                return Err(errors::error!(
                                    sqlstate::INVALID_PARAMETER_VALUE,
                                    "invalid value for parameter \"%s\": \"%s\"",
                                    name,
                                    v
                                ));
                            }
                        }
                    }
                }
                None => {
                    if value.is_some() || !valid_custom_name(name) {
                        self.assignable_custom_name(name, false, Severity::Error)?;
                    }
                }
            }
            if value.is_some_and(|v| v.contains('\n')) {
                return Err(errors::error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "parameter value for ALTER SYSTEM must not contain a newline"
                ));
            }
        }
        let dir = self.data_dir.clone().unwrap_or_default();
        let file = "postgresql.auto.conf";
        let mut items = Vec::new();
        if let Some(name) = name {
            if dir.join(file).exists() {
                let (old, _, ok) = parse_config_file(file, false, Some(&dir));
                if !ok {
                    return Err(errors::error!(
                        sqlstate::CONFIG_FILE_ERROR,
                        "could not parse contents of file \"%s\"",
                        file
                    ));
                }
                items = old.into_iter().map(|i| (i.name, i.value)).collect();
            }
            // replace_auto_config_value
            items.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
            if let Some(v) = value {
                items.push((name.to_string(), v.to_string()));
            }
        }
        // write_auto_conf_file, values through escape_single_quotes_ascii
        let mut text = String::from(
            "# Do not edit this file manually!\n# It will be overwritten by the ALTER SYSTEM command.\n",
        );
        for (n, v) in &items {
            let v = v.replace('\\', "\\\\").replace('\'', "''");
            text.push_str(&format!("{n} = '{v}'\n"));
        }
        let tmp = format!("{file}.tmp");
        if let Err(e) = std::fs::write(dir.join(&tmp), text) {
            return Err(errors::error!(
                file_errcode(&e),
                "could not write to file \"%s\": %m",
                tmp.as_str(),
                e.to_string()
            ));
        }
        if let Err(e) = std::fs::rename(dir.join(&tmp), dir.join(file)) {
            let _ = std::fs::remove_file(dir.join(&tmp));
            return Err(errors::error!(
                file_errcode(&e),
                "could not rename file \"%s\" to \"%s\": %m",
                tmp.as_str(),
                file,
                e.to_string()
            ));
        }
        Ok(())
    }

    /// `ProcessConfigFileInternal` with `applySettings`: read
    /// `config_file` (and `postgresql.auto.conf` once the data directory
    /// is known) and apply it. `context` is [`Context::Postmaster`] at
    /// startup, where any error is returned as an ERROR, or
    /// [`Context::Sighup`] for a reload, where errors are LOG messages.
    ///
    /// ponytail: a reload doesn't re-apply environment-derived defaults
    /// or client_encoding for removed entries (upstream's "crock").
    pub fn process_config_file(&mut self, context: Context) -> Result<(), PgError> {
        self.config_file_internal(context, true).map(|_| ())
    }

    /// `show_all_file_settings` (the `pg_file_settings` view): each
    /// setting in the config files, whether it would apply, and why not.
    // ponytail: syntax errors aren't listed as rows (record_config_file_error).
    pub fn file_settings(&self) -> Vec<FileSetting> {
        let mut g = self.clone();
        g.config_file_internal(Context::Sighup, false)
            .unwrap_or_default()
    }

    /// `ProcessConfigFileInternal`: `apply` false only checks (for
    /// [`Guc::file_settings`]).
    fn config_file_internal(
        &mut self,
        context: Context,
        apply: bool,
    ) -> Result<Vec<FileSetting>, PgError> {
        let config_file = self.str("config_file").to_string();
        let data_dir = self.data_dir.clone();
        let mut p = Parse {
            data_dir: data_dir.as_deref(),
            items: Vec::new(),
            msgs: Vec::new(),
        };
        let mut error = false;
        let mut applying = false;
        let mut err_file = config_file.clone();
        let mut items = Vec::new();
        let mut applied = Vec::new();
        let mut errmsg: Vec<Option<String>> = Vec::new();
        let mut extra = Vec::new();
        'bail: {
            if !p.file(&config_file, true, None, 0) {
                error = true;
                break 'bail;
            }
            if data_dir.is_some() {
                if !p.file("postgresql.auto.conf", false, None, 0) {
                    error = true;
                    err_file = "postgresql.auto.conf".into();
                    break 'bail;
                }
            } else {
                // Only data_directory matters before the data dir is known.
                let last = p.items.iter().rposition(|i| i.name == "data_directory");
                p.items = last.map(|i| vec![p.items[i].clone()]).unwrap_or_default();
                if p.items.is_empty() {
                    break 'bail;
                }
            }
            self.messages.append(&mut p.msgs);
            items = std::mem::take(&mut p.items);
            let mut ignore = vec![false; items.len()];
            applied = vec![false; items.len()];
            errmsg = vec![None; items.len()];
            let mut in_file = HashSet::new();
            for (k, item) in items.iter().enumerate() {
                if let Some(id) = self.lookup(&item.name) {
                    if !in_file.insert(id) {
                        for j in 0..k {
                            if items[j].name == item.name {
                                ignore[j] = true;
                            }
                        }
                    }
                } else if !valid_custom_name(&item.name) {
                    self.messages.push(log(
                        sqlstate::UNDEFINED_OBJECT,
                        "unrecognized configuration parameter \"%s\" in file \"%s\" line %d",
                        args![item.name.as_str(), item.file.as_str(), item.line],
                    ));
                    errmsg[k] = Some("unrecognized configuration parameter".into());
                    error = true;
                    err_file = item.file.clone();
                }
            }
            if error {
                break 'bail;
            }
            applying = true;

            // Settings removed from the file go back to their defaults.
            for id in 0..self.vars.len() + self.custom.len() {
                if self.var(id).reset_source != Source::File || in_file.contains(&id) {
                    continue;
                }
                let name = self.name(id).to_string();
                if self.def(id).context < Context::Sighup {
                    self.var_mut(id).pending_restart = true;
                    self.messages.push(log(
                        sqlstate::CANT_CHANGE_RUNTIME_PARAM,
                        "parameter \"%s\" cannot be changed without restarting the server",
                        args![name.as_str()],
                    ));
                    extra.push(format!(
                        "parameter \"{name}\" cannot be changed without restarting the server"
                    ));
                    error = true;
                    continue;
                }
                if !apply {
                    continue;
                }
                let old = self.var(id).source;
                let var = self.var_mut(id);
                var.reset_source = Source::Default;
                if var.source == Source::File {
                    var.source = Source::Default;
                }
                for st in var.stack.iter_mut().filter(|s| s.source == Source::File) {
                    st.source = Source::Default;
                }
                self.track_nondef(id, old);
                let r = self.set_ext(
                    &name,
                    None,
                    context,
                    Source::Default,
                    Action::Set,
                    true,
                    None,
                    false,
                )?;
                if r == SetResult::Applied && context == Context::Sighup {
                    self.messages.push(log(
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "parameter \"%s\" removed from configuration file, reset to default",
                        args![name],
                    ));
                }
            }

            for (k, item) in items.iter().enumerate() {
                if ignore[k] {
                    continue;
                }
                let pre = (context == Context::Sighup && !self.backend && apply)
                    .then(|| self.get(&item.name).unwrap_or_default());
                let r = self.set_ext(
                    &item.name,
                    Some(&item.value),
                    context,
                    Source::File,
                    Action::Set,
                    apply,
                    None,
                    false,
                )?;
                applied[k] = r != SetResult::Failed;
                match r {
                    SetResult::Applied => {
                        if let Some(pre) = pre
                            && self.get(&item.name).unwrap_or_default() != pre
                        {
                            self.messages.push(log(
                                sqlstate::SUCCESSFUL_COMPLETION,
                                "parameter \"%s\" changed to \"%s\"",
                                args![item.name.as_str(), item.value.as_str()],
                            ));
                        }
                    }
                    SetResult::Failed => {
                        error = true;
                        errmsg[k] = Some("setting could not be applied".into());
                        err_file = item.file.clone();
                    }
                    SetResult::NotApplied => {}
                }
                if r != SetResult::Failed && apply {
                    self.set_sourcefile(&item.name, &item.file, item.line);
                }
            }
        }
        self.messages.append(&mut p.msgs);
        if !apply {
            let mut out: Vec<FileSetting> = (items.into_iter().zip(applied).zip(errmsg))
                .map(|((i, applied), error)| FileSetting {
                    file: Some(i.file),
                    line: Some(i.line),
                    name: Some(i.name),
                    setting: Some(i.value),
                    applied,
                    error,
                })
                .collect();
            out.extend(extra.into_iter().map(|e| FileSetting {
                file: None,
                line: None,
                name: None,
                setting: None,
                applied: false,
                error: Some(e),
            }));
            return Ok(out);
        }
        if !error {
            return Ok(Vec::new());
        }
        let code = sqlstate::CONFIG_FILE_ERROR;
        if context == Context::Postmaster {
            return Err(errors::error!(
                code,
                "configuration file \"%s\" contains errors",
                err_file
            ));
        }
        self.messages.push(if applying {
            log(
                code,
                "configuration file \"%s\" contains errors; unaffected changes were applied",
                args![err_file],
            )
        } else {
            log(
                code,
                "configuration file \"%s\" contains errors; no changes were applied",
                args![err_file],
            )
        });
        Ok(Vec::new())
    }

    /// `SelectConfigFiles`: find `postgresql.conf` (the `config_file`
    /// parameter if set, else in `data_dir`), read it and
    /// `postgresql.auto.conf`, and set data_directory, hba_file, ident_file
    /// and hosts_file. Call after the command line (`-c`, Source::Argv).
    pub fn select_config_files(&mut self, data_dir: &Path, progname: &str) -> Result<(), PgError> {
        let configdir = make_absolute(data_dir);
        if let Err(e) = std::fs::metadata(&configdir) {
            let mut err = report!(
                Fatal,
                file_errcode(&e),
                "%s: could not access directory \"%s\": %m",
                progname,
                configdir.as_str(),
                strerror(&e)
            );
            if e.kind() == io::ErrorKind::NotFound {
                err = err.hint(
                    "Run initdb or pg_basebackup to initialize a PostgreSQL data directory.",
                    vec![],
                );
            }
            return Err(err);
        }
        let fname = match self.str("config_file") {
            "" => format!("{configdir}/postgresql.conf"),
            f => make_absolute(Path::new(f)),
        };
        self.set_internal("config_file", &fname, Context::Postmaster, Source::Override);
        if let Err(e) = std::fs::metadata(&fname) {
            return Err(report!(
                Fatal,
                file_errcode(&e),
                "%s: could not access the server configuration file \"%s\": %m",
                progname,
                fname.as_str(),
                strerror(&e)
            ));
        }
        self.data_dir = None;
        self.process_config_file(Context::Postmaster)?;
        let dd = match self.str("data_directory") {
            "" => configdir.clone(),
            d => make_absolute(Path::new(d)),
        };
        self.data_dir = Some(PathBuf::from(&dd));
        self.set_internal("data_directory", &dd, Context::Postmaster, Source::Override);
        // the flag (command line) decides these boot values before the file is read
        if self.bool("ferrogres.allow_classical_crypto") {
            for n in ["ssl_groups", "ssl_min_protocol_version"] {
                let _ = self.set(n, None, Context::Postmaster, Source::Default, Action::Set);
            }
        }
        self.process_config_file(Context::Postmaster)?;
        self.set_internal(
            "timezone_abbreviations",
            "Default",
            Context::Postmaster,
            Source::DynamicDefault,
        );
        for (guc, file) in [
            ("hba_file", "pg_hba.conf"),
            ("ident_file", "pg_ident.conf"),
            ("hosts_file", "pg_hosts.conf"),
        ] {
            let f = match self.str(guc) {
                "" => format!("{configdir}/{file}"),
                f => make_absolute(Path::new(f)),
            };
            self.set_internal(guc, &f, Context::Postmaster, Source::Override);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lex(s: &str) -> Vec<(Tok, String)> {
        let mut lx = Lexer {
            b: s.as_bytes(),
            i: 0,
            line: 1,
            text: &[],
        };
        let mut out = Vec::new();
        loop {
            let t = lx.next();
            if t == Tok::Eof {
                return out;
            }
            out.push((t, String::from_utf8_lossy(lx.text).into()));
        }
    }

    #[test]
    fn tokens() {
        use Tok::*;
        let t = |x: Tok, s: &str| (x, s.to_string());
        assert_eq!(
            lex("a.b = 'x''y' # c\nwork_mem 64MB\n"),
            [
                t(QualifiedId, "a.b"),
                t(Equals, "="),
                t(String, "'x''y'"),
                t(Eol, "\n"),
                t(Id, "work_mem"),
                t(Integer, "64MB"),
                t(Eol, "\n")
            ]
        );
        assert_eq!(
            lex("x = /tmp/a.b"),
            [
                t(Id, "x"),
                t(Equals, "="),
                t(Error, "/"),
                t(UnquotedString, "tmp/a.b")
            ]
        );
        assert_eq!(
            lex("0x1Fkb -1.5e3 . 1.5GB"),
            [
                t(Integer, "0x1Fkb"),
                t(Real, "-1.5e3"),
                t(Real, "."),
                t(Real, "1.5"),
                t(Id, "GB")
            ]
        );
        assert_eq!(
            lex("a.b.c 'x"),
            [t(UnquotedString, "a.b.c"), t(Error, "'"), t(Id, "x")]
        );
        assert_eq!(lex("'a\\'b'"), [t(String, "'a\\'b'")]);
    }

    #[test]
    fn deescape() {
        assert_eq!(deescape_quoted_string(b"'a''b\\n\\101\\x'"), b"a'b\nAx");
    }
}
