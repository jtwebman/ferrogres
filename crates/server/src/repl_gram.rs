//! The walsender's command language: replication/repl_scanner.l and
//! repl_gram.y. Keywords are upper case only (the scanner is case
//! sensitive); other words are identifiers, folded to lower case.

use errors::{PgError, error, sqlstate};

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Kw(&'static str),
    Ident(String),
    Str(String),
    Uint(u32),
    Recptr(u64),
    Char(u8),
}

const KEYWORDS: [&str; 21] = [
    "BASE_BACKUP",
    "IDENTIFY_SYSTEM",
    "READ_REPLICATION_SLOT",
    "SHOW",
    "TIMELINE",
    "START_REPLICATION",
    "CREATE_REPLICATION_SLOT",
    "DROP_REPLICATION_SLOT",
    "ALTER_REPLICATION_SLOT",
    "TIMELINE_HISTORY",
    "PHYSICAL",
    "RESERVE_WAL",
    "LOGICAL",
    "SLOT",
    "TEMPORARY",
    "TWO_PHASE",
    "EXPORT_SNAPSHOT",
    "NOEXPORT_SNAPSHOT",
    "USE_SNAPSHOT",
    "WAIT",
    "UPLOAD_MANIFEST",
];

/// A `generic_option` value.
#[derive(Clone, Debug, PartialEq)]
pub enum OptVal {
    None,
    Str(String),
    Int(u32),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    IdentifySystem,
    ReadReplicationSlot(String),
    Show(String),
    BaseBackup(Vec<(String, OptVal)>),
    CreateSlot {
        name: String,
        temporary: bool,
        /// `None`: physical; else the output plugin.
        plugin: Option<String>,
        options: Vec<(String, OptVal)>,
    },
    DropSlot {
        name: String,
        wait: bool,
    },
    AlterSlot(String, Vec<(String, OptVal)>),
    StartReplication {
        slot: Option<String>,
        logical: bool,
        start: u64,
        /// 0: not given.
        timeline: u32,
        /// A logical slot's plugin options (name, value).
        options: Vec<(String, Option<String>)>,
    },
    TimelineHistory(u32),
    UploadManifest,
}

fn syntax(msg: &str) -> PgError {
    error!(sqlstate::SYNTAX_ERROR, "%s", msg.to_string())
}

/// `downcase_truncate_identifier` / `truncate_identifier`.
fn truncate(mut s: String) -> String {
    let mut n = s.len().min(63);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    s.truncate(n);
    s
}

fn scan(cmd: &str) -> Result<Vec<Tok>, PgError> {
    let b = cmd.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let ident_start = |c: u8| c.is_ascii_alphabetic() || c == b'_' || c >= 0x80;
    let ident_cont = |c: u8| ident_start(c) || c.is_ascii_digit() || c == b'$';
    while i < b.len() {
        let c = b[i];
        if matches!(c, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'\x0b') {
            i += 1;
            continue;
        }
        // {hexdigit}+\/{hexdigit}+ beats {digit}+ and {identifier} when
        // it is the longest match
        let hex = b[i..].iter().take_while(|c| c.is_ascii_hexdigit()).count();
        if hex > 0 && b.get(i + hex) == Some(&b'/') {
            let lo = b[i + hex + 1..]
                .iter()
                .take_while(|c| c.is_ascii_hexdigit())
                .count();
            if lo > 0 {
                let hi_s = &cmd[i..i + hex];
                let lo_s = &cmd[i + hex + 1..i + hex + 1 + lo];
                let (Ok(hi), Ok(lo_v)) =
                    (u32::from_str_radix(hi_s, 16), u32::from_str_radix(lo_s, 16))
                else {
                    return Err(syntax("invalid streaming start location"));
                };
                out.push(Tok::Recptr((hi as u64) << 32 | lo_v as u64));
                i += hex + 1 + lo;
                continue;
            }
        }
        if c.is_ascii_digit() {
            let n = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
            // strtoul
            let v = cmd[i..i + n].parse::<u64>().unwrap_or(u64::MAX);
            out.push(Tok::Uint(v.min(u32::MAX as u64) as u32));
            i += n;
            continue;
        }
        if ident_start(c) {
            let n = b[i..].iter().take_while(|&&c| ident_cont(c)).count();
            let w = &cmd[i..i + n];
            out.push(match KEYWORDS.iter().find(|k| **k == w) {
                Some(k) => Tok::Kw(k),
                None => Tok::Ident(truncate(w.to_ascii_lowercase())),
            });
            i += n;
            continue;
        }
        if c == b'\'' || c == b'"' {
            let mut s = Vec::new();
            i += 1;
            loop {
                match b.get(i) {
                    None => return Err(syntax("unterminated quoted string")),
                    Some(&q) if q == c => {
                        if b.get(i + 1) == Some(&c) {
                            s.push(c);
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    }
                    Some(&x) => {
                        s.push(x);
                        i += 1;
                    }
                }
            }
            let s = String::from_utf8_lossy(&s).into_owned();
            out.push(if c == b'"' {
                Tok::Ident(truncate(s))
            } else {
                Tok::Str(s)
            });
            continue;
        }
        out.push(Tok::Char(c));
        i += 1;
    }
    Ok(out)
}

/// `replication_scanner_is_replication_command`: does `cmd` start with a
/// walsender command keyword?
pub fn is_replication_command(cmd: &str) -> bool {
    // an unterminated quote further on is a syntax error of the command
    let first = match scan(cmd) {
        Ok(t) => t.into_iter().next(),
        Err(_) => scan_first(cmd),
    };
    matches!(
        first,
        Some(Tok::Kw(
            "IDENTIFY_SYSTEM"
                | "BASE_BACKUP"
                | "START_REPLICATION"
                | "CREATE_REPLICATION_SLOT"
                | "DROP_REPLICATION_SLOT"
                | "ALTER_REPLICATION_SLOT"
                | "READ_REPLICATION_SLOT"
                | "TIMELINE_HISTORY"
                | "UPLOAD_MANIFEST"
                | "SHOW"
        ))
    )
}

/// The first word of `cmd`, if it is a keyword.
fn scan_first(cmd: &str) -> Option<Tok> {
    let w: String = (cmd.trim_start().chars())
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    KEYWORDS.iter().find(|k| **k == w).map(|k| Tok::Kw(k))
}

struct P {
    t: Vec<Tok>,
    i: usize,
}

impl P {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn next(&mut self) -> Option<Tok> {
        let t = self.t.get(self.i).cloned();
        self.i += 1;
        t
    }
    fn kw(&mut self, k: &str) -> bool {
        if matches!(self.peek(), Some(Tok::Kw(x)) if *x == k) {
            self.i += 1;
            return true;
        }
        false
    }
    fn ch(&mut self, c: u8) -> bool {
        if self.peek() == Some(&Tok::Char(c)) {
            self.i += 1;
            return true;
        }
        false
    }
    fn ident(&mut self) -> Result<String, PgError> {
        match self.next() {
            Some(Tok::Ident(s)) => Ok(s),
            _ => Err(syntax("syntax error")),
        }
    }
    fn uint(&mut self) -> Result<u32, PgError> {
        match self.next() {
            Some(Tok::Uint(n)) => Ok(n),
            _ => Err(syntax("syntax error")),
        }
    }
    /// `var_name`.
    fn var_name(&mut self) -> Result<String, PgError> {
        let mut s = self.ident()?;
        while self.ch(b'.') {
            s = format!("{s}.{}", self.ident()?);
        }
        Ok(s)
    }
    /// `ident_or_keyword`.
    fn opt_name(&mut self) -> Result<String, PgError> {
        match self.next() {
            Some(Tok::Ident(s)) => Ok(s),
            Some(Tok::Kw(k)) => Ok(k.to_ascii_lowercase()),
            _ => Err(syntax("syntax error")),
        }
    }
    /// `generic_option_list` (after the open paren, through the close).
    fn generic_options(&mut self) -> Result<Vec<(String, OptVal)>, PgError> {
        let mut out = Vec::new();
        loop {
            let name = self.opt_name()?;
            let val = match self.peek() {
                Some(Tok::Ident(s)) | Some(Tok::Str(s)) => {
                    let v = OptVal::Str(s.clone());
                    self.i += 1;
                    v
                }
                Some(Tok::Uint(n)) => {
                    let v = OptVal::Int(*n);
                    self.i += 1;
                    v
                }
                _ => OptVal::None,
            };
            out.push((name, val));
            if self.ch(b')') {
                return Ok(out);
            }
            if !self.ch(b',') {
                return Err(syntax("syntax error"));
            }
        }
    }
    fn timeline(&mut self) -> Result<u32, PgError> {
        let n = self.uint()?;
        if n == 0 {
            return Err(error!(sqlstate::SYNTAX_ERROR, "invalid timeline %u", n));
        }
        Ok(n)
    }

    fn command(&mut self) -> Result<Command, PgError> {
        let Some(Tok::Kw(k)) = self.next() else {
            return Err(syntax("syntax error"));
        };
        Ok(match k {
            "IDENTIFY_SYSTEM" => Command::IdentifySystem,
            "READ_REPLICATION_SLOT" => Command::ReadReplicationSlot(self.var_name()?),
            "SHOW" => Command::Show(self.var_name()?),
            "BASE_BACKUP" => {
                let mut options = Vec::new();
                if self.ch(b'(') {
                    options = self.generic_options()?;
                }
                Command::BaseBackup(options)
            }
            "CREATE_REPLICATION_SLOT" => {
                let name = self.ident()?;
                let temporary = self.kw("TEMPORARY");
                let plugin = if self.kw("PHYSICAL") {
                    None
                } else if self.kw("LOGICAL") {
                    Some(self.ident()?)
                } else {
                    return Err(syntax("syntax error"));
                };
                let mut options = Vec::new();
                if self.ch(b'(') {
                    options = self.generic_options()?;
                } else {
                    // create_slot_legacy_opt_list
                    loop {
                        let o = match self.peek() {
                            Some(Tok::Kw("EXPORT_SNAPSHOT")) => {
                                ("snapshot", OptVal::Str("export".into()))
                            }
                            Some(Tok::Kw("NOEXPORT_SNAPSHOT")) => {
                                ("snapshot", OptVal::Str("nothing".into()))
                            }
                            Some(Tok::Kw("USE_SNAPSHOT")) => {
                                ("snapshot", OptVal::Str("use".into()))
                            }
                            Some(Tok::Kw("RESERVE_WAL")) => {
                                ("reserve_wal", OptVal::Str("true".into()))
                            }
                            Some(Tok::Kw("TWO_PHASE")) => ("two_phase", OptVal::Str("true".into())),
                            _ => break,
                        };
                        self.i += 1;
                        options.push((o.0.to_string(), o.1));
                    }
                }
                Command::CreateSlot {
                    name,
                    temporary,
                    plugin,
                    options,
                }
            }
            "DROP_REPLICATION_SLOT" => {
                let name = self.ident()?;
                Command::DropSlot {
                    name,
                    wait: self.kw("WAIT"),
                }
            }
            "ALTER_REPLICATION_SLOT" => {
                let name = self.ident()?;
                if !self.ch(b'(') {
                    return Err(syntax("syntax error"));
                }
                Command::AlterSlot(name, self.generic_options()?)
            }
            "START_REPLICATION" => {
                let slot = if self.kw("SLOT") {
                    Some(self.ident()?)
                } else {
                    None
                };
                if slot.is_some() && self.kw("LOGICAL") {
                    let Some(Tok::Recptr(start)) = self.next() else {
                        return Err(syntax("syntax error"));
                    };
                    // plugin_options
                    let mut options = Vec::new();
                    if self.ch(b'(') {
                        loop {
                            let name = self.ident()?;
                            let mut v = None;
                            if let Some(Tok::Str(s)) = self.peek() {
                                v = Some(s.clone());
                                self.i += 1;
                            }
                            options.push((name, v));
                            if self.ch(b')') {
                                break;
                            }
                            if !self.ch(b',') {
                                return Err(syntax("syntax error"));
                            }
                        }
                    }
                    return self.end(Command::StartReplication {
                        slot,
                        logical: true,
                        start,
                        timeline: 0,
                        options,
                    });
                }
                self.kw("PHYSICAL");
                let Some(Tok::Recptr(start)) = self.next() else {
                    return Err(syntax("syntax error"));
                };
                let timeline = if self.kw("TIMELINE") {
                    self.timeline()?
                } else {
                    0
                };
                Command::StartReplication {
                    slot,
                    logical: false,
                    start,
                    timeline,
                    options: Vec::new(),
                }
            }
            "TIMELINE_HISTORY" => Command::TimelineHistory(self.timeline()?),
            "UPLOAD_MANIFEST" => Command::UploadManifest,
            _ => return Err(syntax("syntax error")),
        })
        .and_then(|c| self.end(c))
    }

    /// `opt_semicolon`, then nothing.
    fn end(&mut self, c: Command) -> Result<Command, PgError> {
        self.ch(b';');
        if self.i < self.t.len() {
            return Err(syntax("syntax error"));
        }
        Ok(c)
    }
}

/// `replication_yyparse`.
pub fn parse(cmd: &str) -> Result<Command, PgError> {
    let mut p = P {
        t: scan(cmd)?,
        i: 0,
    };
    p.command()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(parse("IDENTIFY_SYSTEM;").unwrap(), Command::IdentifySystem);
        assert_eq!(
            parse("START_REPLICATION SLOT \"s1\" 0/3000000 TIMELINE 1").unwrap(),
            Command::StartReplication {
                slot: Some("s1".into()),
                logical: false,
                start: 0x300_0000,
                timeline: 1,
                options: vec![]
            }
        );
        assert_eq!(
            parse("START_REPLICATION PHYSICAL 1A/F").unwrap(),
            Command::StartReplication {
                slot: None,
                logical: false,
                start: 0x1A_0000_000F,
                timeline: 0,
                options: vec![]
            }
        );
        assert_eq!(
            parse("START_REPLICATION SLOT \"s\" LOGICAL 0/0 (\"include-xids\" '0', \"x\")")
                .unwrap(),
            Command::StartReplication {
                slot: Some("s".into()),
                logical: true,
                start: 0,
                timeline: 0,
                options: vec![
                    ("include-xids".into(), Some("0".into())),
                    ("x".into(), None)
                ]
            }
        );
        assert_eq!(
            parse("CREATE_REPLICATION_SLOT s TEMPORARY PHYSICAL RESERVE_WAL").unwrap(),
            Command::CreateSlot {
                name: "s".into(),
                temporary: true,
                plugin: None,
                options: vec![("reserve_wal".into(), OptVal::Str("true".into()))]
            }
        );
        assert_eq!(
            parse("CREATE_REPLICATION_SLOT s PHYSICAL (RESERVE_WAL)").unwrap(),
            Command::CreateSlot {
                name: "s".into(),
                temporary: false,
                plugin: None,
                options: vec![("reserve_wal".into(), OptVal::None)]
            }
        );
        assert_eq!(
            parse("SHOW wal_segment_size").unwrap(),
            Command::Show("wal_segment_size".into())
        );
        assert!(parse("TIMELINE_HISTORY 0").is_err());
        assert!(parse("IDENTIFY_SYSTEM x").is_err());
        assert!(is_replication_command("  SHOW x"));
        assert!(!is_replication_command("select 1"));
        assert!(!is_replication_command("identify_system"));
    }
}
