//! initdb's command line: getopt_long with GNU-style permutation and
//! unique-prefix abbreviations, and the --help text.

/// An option code: the short letter, or a small integer for long-only options.
pub type Code = i32;

pub const LOCALE: Code = 1;
pub const LC_COLLATE: Code = 2;
pub const LC_CTYPE: Code = 3;
pub const LC_MONETARY: Code = 4;
pub const LC_NUMERIC: Code = 5;
pub const LC_TIME: Code = 6;
pub const LC_MESSAGES: Code = 7;
pub const NO_LOCALE: Code = 8;
pub const PWFILE: Code = 9;
pub const AUTH_LOCAL: Code = 10;
pub const AUTH_HOST: Code = 11;
pub const WAL_SEGSIZE: Code = 12;
pub const NO_INSTRUCTIONS: Code = 13;
pub const DISCARD_CACHES: Code = 14;
pub const LOCALE_PROVIDER: Code = 15;
pub const BUILTIN_LOCALE: Code = 16;
pub const ICU_LOCALE: Code = 17;
pub const ICU_RULES: Code = 18;
pub const SYNC_METHOD: Code = 19;
pub const NO_DATA_CHECKSUMS: Code = 20;
pub const NO_SYNC_DATA_FILES: Code = 21;
pub const HELP: Code = '?' as Code;

const SHORT_ARG: &str = "AcDELTUX";
const SHORT_FLAG: &str = "dgknNsSW";

const LONG: &[(&str, bool, Code)] = &[
    ("pgdata", true, 'D' as Code),
    ("encoding", true, 'E' as Code),
    ("locale", true, LOCALE),
    ("lc-collate", true, LC_COLLATE),
    ("lc-ctype", true, LC_CTYPE),
    ("lc-monetary", true, LC_MONETARY),
    ("lc-numeric", true, LC_NUMERIC),
    ("lc-time", true, LC_TIME),
    ("lc-messages", true, LC_MESSAGES),
    ("no-locale", false, NO_LOCALE),
    ("text-search-config", true, 'T' as Code),
    ("auth", true, 'A' as Code),
    ("auth-local", true, AUTH_LOCAL),
    ("auth-host", true, AUTH_HOST),
    ("pwprompt", false, 'W' as Code),
    ("pwfile", true, PWFILE),
    ("username", true, 'U' as Code),
    ("help", false, HELP),
    ("version", false, 'V' as Code),
    ("debug", false, 'd' as Code),
    ("show", false, 's' as Code),
    ("noclean", false, 'n' as Code),
    ("no-clean", false, 'n' as Code),
    ("nosync", false, 'N' as Code),
    ("no-sync", false, 'N' as Code),
    ("no-instructions", false, NO_INSTRUCTIONS),
    ("set", true, 'c' as Code),
    ("sync-only", false, 'S' as Code),
    ("waldir", true, 'X' as Code),
    ("wal-segsize", true, WAL_SEGSIZE),
    ("data-checksums", false, 'k' as Code),
    ("allow-group-access", false, 'g' as Code),
    ("discard-caches", false, DISCARD_CACHES),
    ("locale-provider", true, LOCALE_PROVIDER),
    ("builtin-locale", true, BUILTIN_LOCALE),
    ("icu-locale", true, ICU_LOCALE),
    ("icu-rules", true, ICU_RULES),
    ("sync-method", true, SYNC_METHOD),
    ("no-data-checksums", false, NO_DATA_CHECKSUMS),
    ("no-sync-data-files", false, NO_SYNC_DATA_FILES),
];

pub struct Parsed {
    /// (code, argument) in command-line order.
    pub opts: Vec<(Code, Option<String>)>,
    pub operands: Vec<String>,
}

/// `getopt_long(argc, argv, "A:c:dD:E:gkL:nNsST:U:WX:", ...)`; the error is
/// getopt's complaint (the caller adds the "Try --help" hint).
pub fn parse(args: &[String]) -> Result<Parsed, String> {
    let mut p = Parsed {
        opts: vec![],
        operands: vec![],
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--" {
            p.operands.extend(it.by_ref().cloned());
        } else if let Some(long) = a.strip_prefix("--") {
            let (name, val) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (long, None),
            };
            let exact = LONG.iter().find(|l| l.0 == name);
            let cands: Vec<_> = LONG.iter().filter(|l| l.0.starts_with(name)).collect();
            // abbreviations that name one code (--noclean / --no-clean) are fine
            let found = exact.or_else(|| {
                (cands.iter().all(|c| c.2 == cands[0].2))
                    .then(|| cands.first().copied())
                    .flatten()
            });
            let Some(&(n, has_arg, code)) = found else {
                return Err(if cands.is_empty() {
                    format!("unrecognized option '--{name}'")
                } else {
                    format!("option '--{name}' is ambiguous")
                });
            };
            let arg = match (has_arg, val) {
                (true, Some(v)) => Some(v),
                (true, None) => Some(
                    it.next()
                        .cloned()
                        .ok_or_else(|| format!("option '--{n}' requires an argument"))?,
                ),
                (false, None) => None,
                (false, Some(_)) => {
                    return Err(format!("option '--{n}' doesn't allow an argument"));
                }
            };
            p.opts.push((code, arg));
        } else if a.len() > 1 && a.starts_with('-') {
            let mut chars = a[1..].char_indices();
            for (i, c) in chars.by_ref() {
                if SHORT_FLAG.contains(c) {
                    p.opts.push((c as Code, None));
                } else if c == '?' {
                    p.opts.push((HELP, None));
                } else if c == 'V' {
                    p.opts.push(('V' as Code, None));
                } else if SHORT_ARG.contains(c) {
                    let rest = &a[1 + i + 1..];
                    let v = if rest.is_empty() {
                        it.next()
                            .cloned()
                            .ok_or_else(|| format!("option requires an argument -- '{c}'"))?
                    } else {
                        rest.to_string()
                    };
                    p.opts.push((c as Code, Some(v)));
                    break;
                } else {
                    return Err(format!("invalid option -- '{c}'"));
                }
            }
        } else {
            p.operands.push(a.clone());
        }
    }
    Ok(p)
}

pub const USAGE: &str = "%s initializes a PostgreSQL database cluster.

Usage:
  %s [OPTION]... [DATADIR]

Options:
  -A, --auth=METHOD         default authentication method for local connections
      --auth-host=METHOD    default authentication method for local TCP/IP connections
      --auth-local=METHOD   default authentication method for local-socket connections
 [-D, --pgdata=]DATADIR     location for this database cluster
  -E, --encoding=ENCODING   set default encoding for new databases
  -g, --allow-group-access  allow group read/execute on data directory
      --icu-locale=LOCALE   set ICU locale ID for new databases
      --icu-rules=RULES     set additional ICU collation rules for new databases
  -k, --data-checksums      use data page checksums
      --locale=LOCALE       set default locale for new databases
      --lc-collate=, --lc-ctype=, --lc-messages=LOCALE
      --lc-monetary=, --lc-numeric=, --lc-time=LOCALE
                            set default locale in the respective category for
                            new databases (default taken from environment)
      --no-locale           equivalent to --locale=C
      --builtin-locale=LOCALE
                            set builtin locale name for new databases
      --locale-provider={builtin|libc|icu}
                            set default locale provider for new databases
      --no-data-checksums   do not use data page checksums
      --pwfile=FILE         read password for the new superuser from file
  -T, --text-search-config=CFG
                            default text search configuration
  -U, --username=NAME       database superuser name
  -W, --pwprompt            prompt for a password for the new superuser
  -X, --waldir=WALDIR       location for the write-ahead log directory
      --wal-segsize=SIZE    size of WAL segments, in megabytes

Less commonly used options:
  -c, --set NAME=VALUE      override default setting for server parameter
  -d, --debug               generate lots of debugging output
      --discard-caches      set debug_discard_caches=1
  -L DIRECTORY              where to find the input files
  -n, --no-clean            do not clean up after errors
  -N, --no-sync             do not wait for changes to be written safely to disk
      --no-sync-data-files  do not sync files within database directories
      --no-instructions     do not print instructions for next steps
  -s, --show                show internal settings, then exit
      --sync-method=METHOD  set method for syncing files to disk
  -S, --sync-only           only sync database files to disk, then exit

Other options:
  -V, --version             output version information, then exit
  -?, --help                show this help, then exit

If the data directory is not specified, the environment variable PGDATA
is used.

Report bugs to <pgsql-bugs@lists.postgresql.org>.
PostgreSQL home page: <https://www.postgresql.org/>
";

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &[&str]) -> Result<Parsed, String> {
        parse(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn permutes_and_abbreviates() {
        let r = p(&[
            "data",
            "--sync-m",
            "fsync",
            "-kN",
            "-Ux",
            "--no-clean",
            "--set=a=b",
        ])
        .unwrap();
        assert_eq!(r.operands, ["data"]);
        let codes: Vec<_> = r.opts.iter().map(|o| o.0).collect();
        assert_eq!(
            codes,
            [
                SYNC_METHOD,
                'k' as i32,
                'N' as i32,
                'U' as i32,
                'n' as i32,
                'c' as i32
            ]
        );
        assert_eq!(r.opts[5].1.as_deref(), Some("a=b"));
        assert!(p(&["--invalid-option"]).is_err());
        assert!(p(&["--no-"]).is_err()); // ambiguous
        assert!(p(&["--noc"]).is_ok());
    }
}
