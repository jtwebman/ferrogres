//! Time zone abbreviation sets (`timezone_abbreviations`), read like
//! `src/backend/utils/misc/tzparser.c` and converted like datetime.c
//! `ConvertTimeZoneAbbrevs`. The `Default` set is compiled in from
//! `upstream/src/timezone/tznames/Default`.
//!
//! Errors are what guc.c reports for a failed `check_timezone_abbreviations`:
//! the tzparser message (`GUC_check_errmsg`) when there is one, else
//! `invalid value for parameter "timezone_abbreviations": "%s"`.

use std::path::Path;
use std::sync::{Arc, LazyLock};

use errors::{PgError, error, sqlstate};

use crate::Result;

/// `TOKMAXLEN`.
const TOKMAXLEN: usize = 10;
const SECS_PER_HOUR: i64 = 3600;
const DEFAULT: &str = include_str!("../../../../upstream/src/timezone/tznames/Default");

/// What an abbreviation means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AbbrevKind {
    /// Fixed UTC offset, seconds east (as written in the file); `D` = DST.
    Fixed { offset: i32, is_dst: bool },
    /// Meaning depends on the date: look up this zone (`DYNTZ`).
    Dynamic(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Abbrev {
    /// Lower-cased abbreviation.
    pub name: String,
    pub kind: AbbrevKind,
}

/// A loaded set, sorted by name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbbrevTable {
    entries: Vec<Abbrev>,
}

/// `tzEntry`: an entry plus where it came from.
struct Entry {
    abbrev: Abbrev,
    filename: String,
    lineno: i32,
}

static DEFAULT_SET: LazyLock<Arc<AbbrevTable>> = LazyLock::new(|| {
    Arc::new(AbbrevTable::load("Default", None).expect("built-in Default set parses"))
});

fn invalid_value(name: &str) -> PgError {
    error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "invalid value for parameter \"%s\": \"%s\"", "timezone_abbreviations", name
    )
}

/// `%m` text for an I/O error (strerror, without Rust's "(os error N)").
fn strerror(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

impl AbbrevTable {
    /// The built-in `Default` set.
    pub fn default_set() -> Arc<AbbrevTable> {
        DEFAULT_SET.clone()
    }

    /// Load set `name` (`load_tzoffsets`): with no `dir`, only the built-in
    /// `Default`; else files from `dir` (stock's
    /// `share/postgresql/timezonesets`). Errors match tzparser.c.
    pub fn load(name: &str, dir: Option<&Path>) -> Result<AbbrevTable> {
        let mut entries = Vec::new();
        parse_tz_file(name, 0, dir, &mut entries, name)?;
        // ConvertTimeZoneAbbrevs: already sorted; tokens fit TOKMAXLEN.
        Ok(AbbrevTable {
            entries: entries.into_iter().map(|e| e.abbrev).collect(),
        })
    }

    /// Binary search for a lower-cased token, comparing at most
    /// `TOKMAXLEN` (10) bytes like datetime.c `datebsearch`.
    pub fn lookup(&self, token: &str) -> Option<&Abbrev> {
        let key = &token.as_bytes()[..token.len().min(TOKMAXLEN)];
        self.entries
            .binary_search_by(|e| e.name.as_bytes().cmp(key))
            .ok()
            .map(|i| &self.entries[i])
    }

    pub fn entries(&self) -> &[Abbrev] {
        &self.entries
    }
}

/// `ParseTzFile`. `top` is the GUC value, for the generic error.
fn parse_tz_file(
    filename: &str,
    depth: i32,
    dir: Option<&Path>,
    out: &mut Vec<Entry>,
    top: &str,
) -> Result<()> {
    if filename.is_empty() || !filename.bytes().all(|c| c.is_ascii_alphabetic()) {
        if depth > 0 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid time zone file name \"%s\"", filename
            ));
        }
        return Err(invalid_value(top));
    }
    if depth > 3 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "time zone file recursion limit exceeded in file \"%s\"", filename
        ));
    }
    let text = match dir {
        None if filename == "Default" => DEFAULT.to_string(),
        None => return Err(invalid_value(top)),
        Some(dir) => match std::fs::read(dir.join(filename)) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(e) => {
                if let Err(de) = std::fs::read_dir(dir) {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "could not open directory \"%s\": %m",
                        dir.display().to_string(),
                        strerror(&de)
                    )
                    .hint(
                        "This may indicate an incomplete PostgreSQL installation, or that the file \"%s\" has been moved away from its proper location.",
                        errors::args![std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default()],
                    ));
                }
                if e.kind() != std::io::ErrorKind::NotFound || depth > 0 {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "could not read time zone file \"%s\": %m",
                        filename,
                        strerror(&e)
                    ));
                }
                return Err(invalid_value(top));
            }
        },
    };

    let mut override_ = false;
    for (i, raw) in text.split_inclusive('\n').enumerate() {
        let lineno = i as i32 + 1;
        // fgets into a 1024-byte buffer
        if raw.len() >= 1023 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "line is too long in time zone file \"%s\", line %d", filename, lineno
            ));
        }
        let line = raw.trim_start_matches(|c: char| crate::is_space(c as u8) && c.is_ascii());
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.len() >= 8 && line[..8].eq_ignore_ascii_case("@INCLUDE") {
            let Some(inc) = line[8..]
                .split([' ', '\t', '\n', '\r'])
                .find(|s| !s.is_empty())
            else {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "@INCLUDE without file name in time zone file \"%s\", line %d",
                    filename,
                    lineno
                ));
            };
            parse_tz_file(inc, depth + 1, dir, out, top)?;
            continue;
        }
        if line.len() >= 9 && line[..9].eq_ignore_ascii_case("@OVERRIDE") {
            override_ = true;
            continue;
        }
        let e = split_tz_line(filename, lineno, line)?;
        let e = validate_tz_entry(e)?;
        add_to_array(out, e, override_)?;
    }
    Ok(())
}

/// `splitTzLine`.
fn split_tz_line(filename: &str, lineno: i32, line: &str) -> Result<Entry> {
    let mut toks = line
        .split([' ', '\t', '\n', '\r'])
        .filter(|s| !s.is_empty());
    let Some(abbrev) = toks.next() else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "missing time zone abbreviation in time zone file \"%s\", line %d", filename, lineno
        ));
    };
    let Some(offset) = toks.next() else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "missing time zone offset in time zone file \"%s\", line %d", filename, lineno
        ));
    };

    let first = offset.as_bytes()[0];
    let (kind, remain) = if first.is_ascii_digit() || first == b'+' || first == b'-' {
        let digits = offset.trim_start_matches(['+', '-']);
        let ok = offset.len() - digits.len() == 1 || first.is_ascii_digit();
        if !ok || digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid number for time zone offset in time zone file \"%s\", line %d",
                filename,
                lineno
            ));
        }
        // strtol clamps; the range check below rejects anything that big.
        let v: i64 = offset
            .parse()
            .unwrap_or(if first == b'-' { i64::MIN } else { i64::MAX });
        let is_dst = toks.next();
        let (dst, rest) = match is_dst {
            Some(d) if d.eq_ignore_ascii_case("D") => (true, toks.next()),
            other => (false, other),
        };
        (
            AbbrevKind::Fixed {
                offset: v.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
                is_dst: dst,
            },
            rest,
        )
    } else {
        (AbbrevKind::Dynamic(offset.to_string()), toks.next())
    };
    if let Some(r) = remain
        && !r.starts_with('#')
    {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid syntax in time zone file \"%s\", line %d", filename, lineno
        ));
    }
    Ok(Entry {
        abbrev: Abbrev {
            name: abbrev.to_string(),
            kind,
        },
        filename: filename.to_string(),
        lineno,
    })
}

/// `validateTzEntry`.
fn validate_tz_entry(mut e: Entry) -> Result<Entry> {
    if e.abbrev.name.len() > TOKMAXLEN {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "time zone abbreviation \"%s\" is too long (maximum %d characters) in time zone file \"%s\", line %d",
            e.abbrev.name.clone(),
            TOKMAXLEN,
            e.filename.clone(),
            e.lineno
        ));
    }
    if let AbbrevKind::Fixed { offset, .. } = e.abbrev.kind
        && (offset as i64 > 14 * SECS_PER_HOUR || (offset as i64) < -14 * SECS_PER_HOUR)
    {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "time zone offset %d is out of range in time zone file \"%s\", line %d",
            offset,
            e.filename.clone(),
            e.lineno
        ));
    }
    e.abbrev.name.make_ascii_lowercase();
    Ok(e)
}

/// `addToArray`: insert keeping `out` sorted (strcmp order).
fn add_to_array(out: &mut Vec<Entry>, e: Entry, override_: bool) -> Result<()> {
    match out.binary_search_by(|m| m.abbrev.name.as_bytes().cmp(e.abbrev.name.as_bytes())) {
        Ok(i) => {
            let m = &mut out[i];
            if m.abbrev.kind == e.abbrev.kind {
                return Ok(());
            }
            if override_ {
                m.abbrev.kind = e.abbrev.kind;
                return Ok(());
            }
            Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "time zone abbreviation \"%s\" is multiply defined",
                e.abbrev.name.clone()
            )
            .detail(
                "Entry in time zone file \"%s\", line %d, conflicts with entry in file \"%s\", line %d.",
                errors::args![m.filename.clone(), m.lineno, e.filename.clone(), e.lineno],
            ))
        }
        Err(i) => {
            out.insert(i, e);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_set() {
        let t = AbbrevTable::default_set();
        assert!(t.entries().windows(2).all(|w| w[0].name < w[1].name));
        assert_eq!(
            t.lookup("pst").unwrap().kind,
            AbbrevKind::Fixed {
                offset: -28800,
                is_dst: false
            }
        );
        assert_eq!(
            t.lookup("cest").unwrap().kind,
            AbbrevKind::Fixed {
                offset: 7200,
                is_dst: true
            }
        );
        assert_eq!(
            t.lookup("msk").unwrap().kind,
            AbbrevKind::Dynamic("Europe/Moscow".into())
        );
        assert!(t.lookup("xyz").is_none());
    }

    #[test]
    fn files() {
        let Some(share) = crate::datetime::TzDb::find_share_dir() else {
            return;
        };
        let dir = share.join("timezonesets");
        let file = AbbrevTable::load("Default", Some(&dir)).unwrap();
        assert_eq!(&file, &*AbbrevTable::default_set());
        let au = AbbrevTable::load("Australia", Some(&dir)).unwrap();
        assert_eq!(
            au.lookup("est").unwrap().kind,
            AbbrevKind::Fixed {
                offset: 36000,
                is_dst: false
            }
        );
        let e = AbbrevTable::load("NoSuch", Some(&dir)).unwrap_err();
        assert_eq!(
            e.message.render(),
            "invalid value for parameter \"timezone_abbreviations\": \"NoSuch\""
        );
        let e = AbbrevTable::load("../x", Some(&dir)).unwrap_err();
        assert!(e.message.render().starts_with("invalid value"));
    }
}
