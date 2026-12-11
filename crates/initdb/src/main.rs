//! `initdb`: create a database cluster. Follows src/bin/initdb/initdb.c step
//! for step (same options, output text, file contents and order of the
//! post-bootstrap SQL), running `postgres --boot` and `postgres --single`
//! (ours: `ferrogres`) like stock does.
//!
//! Where it finds things: the server is `postgres` or `ferrogres` next to
//! this binary; the share directory (postgres.bki, postgresql.conf.sample,
//! ...) is `-L`, else `<bindir>/../share/postgresql`, else (a dev build in
//! `target/`) `build/pg-install/share/postgresql` of an ancestor directory,
//! the stock install `scripts/build-upstream.sh` makes.
//!
//! Differences from stock (see DEVIATIONS.md): md5 authentication is refused;
//! unset `--auth-host` is `scram-sha-256`; `-W` (password prompt) is not
//! supported, use `--pwfile`; the time zone comes from TZ or /etc/localtime.

mod opts;
mod sys;
mod text;

use opts::*;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use text::{escape_quotes, escape_quotes_bki, replace_guc_value, replace_token};

const PG_VERSION: &str = "19.0";
const PG_MAJORVERSION: &str = "19";
const NAMEDATALEN: u32 = 64;
const TEMPLATE0_DB_OID: u32 = 4;
const POSTGRES_DB_OID: u32 = 5;
const DEFAULT_MIN_WAL_SEGS: u32 = 5;
const DEFAULT_MAX_WAL_SEGS: u32 = 64;
/// The ICU locales (name, ...) the server's pg_import_system_collations knows.
const ICU_LOCALES: &str = include_str!("../../query/src/icu_locales.tsv");
const PG_SQL_ASCII: i32 = 0;
const PG_UTF8: i32 = 6;

const BOOT_OPTIONS: &str = "-F -c log_checkpoints=false";
const BACKEND_OPTIONS: &str =
    "--single -F -O -j -c search_path=pg_catalog -c exit_on_error=true -c log_checkpoints=false";

const AUTHTRUST_WARNING: &str = "# CAUTION: Configuring the system for local \"trust\" authentication\n# allows any local user to connect as any PostgreSQL user, including\n# the database superuser.  If you do not trust all your local users,\n# use another authentication method.\n";

const HOST_METHODS: &[&str] = &[
    "trust",
    "reject",
    "scram-sha-256",
    "password",
    "ident",
    "cert",
];
const LOCAL_METHODS: &[&str] = &["trust", "reject", "scram-sha-256", "peer"];

/// Lines already printed to stderr, or none when the message went to stdout.
struct Fail;

type Res<T> = Result<T, Fail>;

fn msg(level: &str, m: &str) {
    let _ = std::io::stdout().flush();
    eprintln!("initdb: {level}{m}");
}
fn error(m: &str) {
    msg("error: ", m)
}
fn detail(m: &str) {
    msg("detail: ", m)
}
fn hint(m: &str) {
    msg("hint: ", m)
}
fn warning(m: &str) {
    msg("warning: ", m)
}
/// `pg_fatal`
fn fatal<T>(m: &str) -> Res<T> {
    error(m);
    Err(Fail)
}
fn out(s: &str) {
    print!("{s}");
    let _ = std::io::stdout().flush();
}
/// strerror text of an I/O error (`%m`).
fn m(e: &std::io::Error) -> String {
    let s = e.to_string();
    s.split(" (os error").next().unwrap_or(&s).to_string()
}
fn try_help() {
    hint("Try \"initdb --help\" for more information.");
}

#[derive(Clone, Copy, PartialEq)]
enum Provider {
    Builtin,
    Icu,
    Libc,
}
impl Provider {
    fn name(self) -> &'static str {
        match self {
            Provider::Builtin => "builtin",
            Provider::Icu => "icu",
            Provider::Libc => "libc",
        }
    }
    fn code(self) -> char {
        match self {
            Provider::Builtin => 'b',
            Provider::Icu => 'i',
            Provider::Libc => 'c',
        }
    }
}

struct Initdb {
    share_path: Option<String>,
    pg_data: Option<String>,
    pgdata_native: String,
    encoding: Option<String>,
    locale: Option<String>,
    lc_collate: Option<String>,
    lc_ctype: Option<String>,
    lc_monetary: Option<String>,
    lc_numeric: Option<String>,
    lc_time: Option<String>,
    lc_messages: Option<String>,
    provider: Provider,
    builtin_locale_specified: bool,
    datlocale: Option<String>,
    icu_locale_specified: bool,
    icu_rules: Option<String>,
    default_ts_config: Option<String>,
    username: Option<String>,
    pwfilename: Option<String>,
    superuser_password: Option<String>,
    authmethodhost: Option<String>,
    authmethodlocal: Option<String>,
    extra_gucs: Vec<(String, String)>,
    debug: bool,
    noclean: bool,
    noinstructions: bool,
    do_sync: bool,
    sync_only: bool,
    show_setting: bool,
    data_checksums: bool,
    xlog_dir: Option<String>,
    wal_segment_size_mb: u32,
    sync_data_files: bool,
    // internal
    encodingid: i32,
    infoversion: String,
    authwarning: bool,
    success: bool,
    made_new_pgdata: bool,
    found_existing_pgdata: bool,
    made_new_xlogdir: bool,
    found_existing_xlogdir: bool,
    group_access: bool,
    extra_options: String,
    backend_exec: PathBuf,
    n_connections: u32,
    n_av_slots: u32,
    n_buffers: u32,
    dsm: &'static str,
    default_timezone: Option<String>,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut me = Initdb::new();
    let r = me.run(&args);
    if r.is_err() && !me.success {
        me.cleanup();
    }
    if r.is_err() {
        std::process::exit(1);
    }
}

impl Initdb {
    fn new() -> Initdb {
        Initdb {
            share_path: None,
            pg_data: None,
            pgdata_native: String::new(),
            encoding: None,
            locale: None,
            lc_collate: None,
            lc_ctype: None,
            lc_monetary: None,
            lc_numeric: None,
            lc_time: None,
            lc_messages: None,
            provider: Provider::Libc,
            builtin_locale_specified: false,
            datlocale: None,
            icu_locale_specified: false,
            icu_rules: None,
            default_ts_config: None,
            username: None,
            pwfilename: None,
            superuser_password: None,
            authmethodhost: None,
            authmethodlocal: None,
            extra_gucs: vec![],
            debug: false,
            noclean: false,
            noinstructions: false,
            do_sync: true,
            sync_only: false,
            show_setting: false,
            data_checksums: true,
            xlog_dir: None,
            wal_segment_size_mb: 16,
            sync_data_files: true,
            encodingid: 0,
            infoversion: String::new(),
            authwarning: false,
            success: false,
            made_new_pgdata: false,
            found_existing_pgdata: false,
            made_new_xlogdir: false,
            found_existing_xlogdir: false,
            group_access: false,
            extra_options: String::new(),
            backend_exec: PathBuf::new(),
            n_connections: 10,
            n_av_slots: 16,
            n_buffers: 50,
            dsm: "posix",
            default_timezone: None,
        }
    }

    fn dir_mode(&self) -> u32 {
        if self.group_access { 0o750 } else { 0o700 }
    }
    fn file_mode(&self) -> u32 {
        if self.group_access { 0o640 } else { 0o600 }
    }
    fn data(&self) -> &str {
        self.pg_data.as_deref().unwrap_or("")
    }
    fn path(&self, rel: &str) -> String {
        format!("{}/{rel}", self.data())
    }
    fn share(&self, f: &str) -> String {
        format!("{}/{f}", self.share_path.as_deref().unwrap_or(""))
    }

    fn run(&mut self, argv: &[String]) -> Res<()> {
        match argv.get(1).map(String::as_str) {
            Some("--help" | "-?") => {
                print!("{}", USAGE.replace("%s", "initdb"));
                return Ok(());
            }
            Some("--version" | "-V") => {
                println!("initdb (PostgreSQL) {PG_VERSION}");
                return Ok(());
            }
            _ => {}
        }
        let parsed = match opts::parse(&argv[1..]) {
            Ok(p) => p,
            Err(e) => {
                error(&e);
                try_help();
                return Err(Fail);
            }
        };
        for (code, arg) in parsed.opts {
            let a = arg.clone().unwrap_or_default();
            match code {
                c if c == 'A' as Code => {
                    self.authmethodhost = Some(a.clone());
                    self.authmethodlocal = Some(a.clone());
                    // ident for host means peer for local, and the reverse
                    if a == "ident" {
                        self.authmethodlocal = Some("peer".into());
                    } else if a == "peer" {
                        self.authmethodhost = Some("ident".into());
                    }
                }
                AUTH_LOCAL => self.authmethodlocal = arg,
                AUTH_HOST => self.authmethodhost = arg,
                c if c == 'c' as Code => {
                    let Some((n, v)) = a.split_once('=') else {
                        error(&format!("-c {a} requires a value"));
                        try_help();
                        return Err(Fail);
                    };
                    self.extra_gucs.push((n.into(), v.into()));
                }
                c if c == 'D' as Code => self.pg_data = arg,
                c if c == 'E' as Code => self.encoding = arg,
                c if c == 'W' as Code => {
                    return fatal(
                        "password prompt is not supported; use --pwfile to set the superuser password",
                    );
                }
                c if c == 'U' as Code => self.username = arg,
                c if c == 'd' as Code => {
                    self.debug = true;
                    out("Running in debug mode.\n");
                }
                c if c == 'n' as Code => {
                    self.noclean = true;
                    out("Running in no-clean mode.  Mistakes will not be cleaned up.\n");
                }
                c if c == 'N' as Code => self.do_sync = false,
                c if c == 'S' as Code => self.sync_only = true,
                c if c == 'k' as Code => self.data_checksums = true,
                c if c == 'L' as Code => self.share_path = arg,
                LOCALE => self.locale = arg,
                opts::LC_COLLATE => self.lc_collate = arg,
                opts::LC_CTYPE => self.lc_ctype = arg,
                opts::LC_MONETARY => self.lc_monetary = arg,
                opts::LC_NUMERIC => self.lc_numeric = arg,
                opts::LC_TIME => self.lc_time = arg,
                opts::LC_MESSAGES => self.lc_messages = arg,
                NO_LOCALE => self.locale = Some("C".into()),
                PWFILE => self.pwfilename = arg,
                c if c == 's' as Code => self.show_setting = true,
                c if c == 'T' as Code => self.default_ts_config = arg,
                c if c == 'X' as Code => self.xlog_dir = arg,
                WAL_SEGSIZE => match a.parse::<u32>() {
                    Ok(n) if (1..=1024).contains(&n) => self.wal_segment_size_mb = n,
                    _ => {
                        error(&format!(
                            "invalid value \"{a}\" for option {}",
                            "--wal-segsize"
                        ));
                        detail("Value must be in the range 1 to 1024.");
                        return Err(Fail);
                    }
                },
                NO_INSTRUCTIONS => self.noinstructions = true,
                c if c == 'g' as Code => self.group_access = true,
                DISCARD_CACHES => self.extra_options += " -c debug_discard_caches=1",
                LOCALE_PROVIDER => {
                    self.provider = match a.as_str() {
                        "builtin" => Provider::Builtin,
                        "icu" => Provider::Icu,
                        "libc" => Provider::Libc,
                        _ => return fatal(&format!("unrecognized locale provider: {a}")),
                    }
                }
                BUILTIN_LOCALE => {
                    self.datlocale = arg;
                    self.builtin_locale_specified = true;
                }
                ICU_LOCALE => {
                    self.datlocale = arg;
                    self.icu_locale_specified = true;
                }
                ICU_RULES => self.icu_rules = arg,
                SYNC_METHOD => match a.as_str() {
                    "fsync" => {}
                    "syncfs" if cfg!(target_os = "linux") => {} // ponytail: syncs file by file
                    "syncfs" => {
                        error("this build does not support sync method \"syncfs\"");
                        return Err(Fail);
                    }
                    _ => {
                        error(&format!("unrecognized sync method: {a}"));
                        return Err(Fail);
                    }
                },
                NO_DATA_CHECKSUMS => self.data_checksums = false,
                NO_SYNC_DATA_FILES => self.sync_data_files = false,
                _ => {
                    try_help();
                    return Err(Fail);
                }
            }
        }
        let mut operands = parsed.operands.into_iter();
        if self.pg_data.is_none() {
            self.pg_data = operands.next();
        }
        if let Some(first) = operands.next() {
            error(&format!(
                "too many command-line arguments (first is \"{first}\")"
            ));
            try_help();
            return Err(Fail);
        }
        if self.builtin_locale_specified && self.provider != Provider::Builtin {
            return fatal(
                "--builtin-locale cannot be specified unless locale provider \"builtin\" is chosen",
            );
        }
        if self.icu_locale_specified && self.provider != Provider::Icu {
            return fatal(
                "--icu-locale cannot be specified unless locale provider \"icu\" is chosen",
            );
        }
        if self.icu_rules.is_some() && self.provider != Provider::Icu {
            return fatal(
                "--icu-rules cannot be specified unless locale provider \"icu\" is chosen",
            );
        }

        if self.sync_only {
            self.setup_pgdata()?;
            if check_dir(self.data()) <= 0 {
                return fatal(&format!(
                    "could not access directory \"{}\": {}",
                    self.data(),
                    m(&std::fs::read_dir(self.data())
                        .err()
                        .unwrap_or(std::io::ErrorKind::NotFound.into()))
                ));
            }
            out("syncing data to disk ... ");
            self.sync_pgdata()?;
            return self.check_ok();
        }

        // check_authmethod_unspecified: local is trust (with the warning),
        // host is scram-sha-256 (the post-quantum rule: DEVIATIONS.md)
        if self.authmethodlocal.is_none() {
            self.authwarning = true;
            self.authmethodlocal = Some("trust".into());
        }
        if self.authmethodhost.is_none() {
            self.authmethodhost = Some("scram-sha-256".into());
        }
        let (local, host) = (self.local_auth(), self.host_auth());
        for (a, valid, conn) in [
            (&local, LOCAL_METHODS, "local"),
            (&host, HOST_METHODS, "host"),
        ] {
            if a == "md5" {
                return fatal(&format!(
                    "md5 authentication is not supported for \"{conn}\" connections; use scram-sha-256"
                ));
            }
            // pg_hba.conf lines here are never hostssl
            if a == "password" {
                return fatal(&format!(
                    "password authentication without TLS is not supported for \"{conn}\" connections; use scram-sha-256"
                ));
            }
            if !valid.contains(&a.as_str()) {
                return fatal(&format!(
                    "invalid authentication method \"{a}\" for \"{conn}\" connections"
                ));
            }
        }
        let pw = |a: &str| a == "scram-sha-256";
        if pw(&local) && pw(&host) && self.pwfilename.is_none() {
            return fatal(
                "must specify a password for the superuser to enable password authentication",
            );
        }
        let seg = self.wal_segment_size_mb;
        if !seg.is_power_of_two() {
            return fatal("argument of --wal-segsize must be a power of two between 1 and 1024");
        }

        self.setup_pgdata()?;
        self.setup_bin_paths(&argv[0])?;
        let effective_user = get_id()?;
        let username = self.username.get_or_insert(effective_user.clone()).clone();
        if username.starts_with("pg_") {
            return fatal(&format!(
                "superuser name \"{username}\" is disallowed; role names cannot begin with \"pg_\""
            ));
        }
        out(&format!(
            "The files belonging to this database system will be owned by user \"{effective_user}\".\nThis user must also own the server process.\n\n"
        ));
        self.set_info_version();
        let files = self.setup_data_file_paths()?;
        self.setup_locale_encoding()?;
        self.setup_text_search();
        out("\n");
        out(if self.data_checksums {
            "Data page checksums are enabled.\n"
        } else {
            "Data page checksums are disabled.\n"
        });
        if let Some(f) = self.pwfilename.clone() {
            self.get_su_pwd(&f)?;
        }
        out("\n");
        self.initialize_data_directory(&files)?;

        if self.do_sync {
            out("syncing data to disk ... ");
            self.sync_pgdata()?;
            self.check_ok()?;
        } else {
            out(
                "\nSync to disk skipped.\nThe data directory might become corrupt if the operating system crashes.\n",
            );
        }
        if self.authwarning {
            out("\n");
            warning("enabling \"trust\" authentication for local connections");
            hint(
                "You can change this by editing pg_hba.conf or using the option -A, or --auth-local and --auth-host, the next time you run initdb.",
            );
        }
        if !self.noinstructions {
            let parent = Path::new(&argv[0])
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let ctl = if parent.is_empty() {
                "pg_ctl".to_string()
            } else {
                format!("{parent}/pg_ctl")
            };
            out(&format!(
                "\nSuccess. You can now start the database server using:\n\n    {} -D {} -l logfile start\n\n",
                shell_quote(&ctl),
                shell_quote(&self.pgdata_native)
            ));
        }
        self.success = true;
        Ok(())
    }

    fn local_auth(&self) -> String {
        self.authmethodlocal.clone().unwrap_or_default()
    }
    fn host_auth(&self) -> String {
        self.authmethodhost.clone().unwrap_or_default()
    }

    /// `cleanup_directories_atexit`
    fn cleanup(&self) {
        let tell = |m: &str| eprintln!("initdb: {m}");
        let rm = |p: &str, whole: bool| {
            let r = if whole {
                std::fs::remove_dir_all(p)
            } else {
                std::fs::read_dir(p).and_then(|rd| {
                    for e in rd.flatten() {
                        let p = e.path();
                        if e.file_type().is_ok_and(|t| t.is_dir()) {
                            std::fs::remove_dir_all(&p)?;
                        } else {
                            std::fs::remove_file(&p)?;
                        }
                    }
                    Ok(())
                })
            };
            r.is_ok()
        };
        let pg = self.data();
        if self.noclean {
            if self.made_new_pgdata || self.found_existing_pgdata {
                tell(&format!(
                    "data directory \"{pg}\" not removed at user's request"
                ));
            }
            if let Some(x) = self
                .xlog_dir
                .as_deref()
                .filter(|_| self.made_new_xlogdir || self.found_existing_xlogdir)
            {
                tell(&format!(
                    "WAL directory \"{x}\" not removed at user's request"
                ));
            }
            return;
        }
        if self.made_new_pgdata {
            tell(&format!("removing data directory \"{pg}\""));
            if !rm(pg, true) {
                warn_failed("failed to remove data directory");
            }
        } else if self.found_existing_pgdata {
            tell(&format!("removing contents of data directory \"{pg}\""));
            if !rm(pg, false) {
                warn_failed("failed to remove contents of data directory");
            }
        }
        if let Some(x) = self.xlog_dir.as_deref() {
            if self.made_new_xlogdir {
                tell(&format!("removing WAL directory \"{x}\""));
                if !rm(x, true) {
                    warn_failed("failed to remove WAL directory");
                }
            } else if self.found_existing_xlogdir {
                tell(&format!("removing contents of WAL directory \"{x}\""));
                if !rm(x, false) {
                    warn_failed("failed to remove contents of WAL directory");
                }
            }
        }
    }

    fn check_ok(&self) -> Res<()> {
        out("ok\n");
        Ok(())
    }

    fn setup_pgdata(&mut self) -> Res<()> {
        if self.pg_data.is_none() {
            match std::env::var("PGDATA") {
                Ok(v) if !v.is_empty() => self.pg_data = Some(v),
                _ => {
                    error("no data directory specified");
                    hint(
                        "You must identify the directory where the data for this database system will reside.  Do this with either the invocation option -D or the environment variable PGDATA.",
                    );
                    return Err(Fail);
                }
            }
        }
        self.pgdata_native = self.data().to_string();
        let mut d = self.data().to_string();
        while d.len() > 1 && d.ends_with('/') {
            d.pop();
        }
        self.pg_data = Some(d);
        Ok(())
    }

    /// `setup_bin_paths`: the server next to us, same version.
    fn setup_bin_paths(&mut self, argv0: &str) -> Res<()> {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(argv0));
        let bindir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
        let found = ["postgres", "ferrogres"]
            .iter()
            .map(|n| bindir.join(n))
            .find(|p| p.is_file());
        let me = exe.display().to_string();
        let Some(backend) = found else {
            return fatal(&format!(
                "program \"postgres\" is needed by initdb but was not found in the same directory as \"{me}\""
            ));
        };
        let v = Command::new(&backend).arg("-V").output();
        let want = format!("postgres (PostgreSQL) {PG_VERSION}\n");
        if !v.is_ok_and(|o| o.status.success() && o.stdout == want.as_bytes()) {
            return fatal(&format!(
                "program \"postgres\" was found by \"{me}\" but was not the same version as initdb"
            ));
        }
        self.backend_exec = backend;
        match &self.share_path {
            Some(p) if !p.starts_with('/') => {
                return fatal("input file location must be an absolute path");
            }
            Some(_) => {}
            None => {
                let mut cands = vec![bindir.join("../share/postgresql")];
                cands.extend(
                    bindir
                        .ancestors()
                        .map(|a| a.join("build/pg-install/share/postgresql")),
                );
                let Some(p) = cands.into_iter().find(|c| c.join("postgres.bki").is_file()) else {
                    return fatal("could not find the share directory (postgres.bki); use -L");
                };
                self.share_path =
                    Some(p.canonicalize().unwrap_or(p).to_string_lossy().into_owned());
            }
        }
        Ok(())
    }

    fn setup_data_file_paths(&mut self) -> Res<Files> {
        let f = Files {
            bki: self.share("postgres.bki"),
            hba: self.share("pg_hba.conf.sample"),
            ident: self.share("pg_ident.conf.sample"),
            hosts: self.share("pg_hosts.conf.sample"),
            conf: self.share("postgresql.conf.sample"),
            dictionary: self.share("snowball_create.sql"),
            info_schema: self.share("information_schema.sql"),
            features: self.share("sql_features.txt"),
            system_constraints: self.share("system_constraints.sql"),
            system_functions: self.share("system_functions.sql"),
            system_views: self.share("system_views.sql"),
        };
        if self.show_setting || self.debug {
            eprintln!(
                "VERSION={PG_VERSION}\nPGDATA={}\nshare_path={}\nPGPATH={}\nPOSTGRES_SUPERUSERNAME={}\nPOSTGRES_BKI={}\nPOSTGRESQL_CONF_SAMPLE={}\nPG_HBA_SAMPLE={}\nPG_IDENT_SAMPLE={}\nPG_HOSTS_SAMPLE={}",
                self.data(),
                self.share_path.as_deref().unwrap_or(""),
                self.backend_exec
                    .parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
                self.username.as_deref().unwrap_or(""),
                f.bki,
                f.conf,
                f.hba,
                f.ident,
                f.hosts
            );
            if self.show_setting {
                std::process::exit(0);
            }
        }
        for p in [
            &f.bki,
            &f.hba,
            &f.ident,
            &f.hosts,
            &f.conf,
            &f.dictionary,
            &f.info_schema,
            &f.features,
            &f.system_constraints,
            &f.system_functions,
            &f.system_views,
        ] {
            match std::fs::metadata(p) {
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        error(&format!("file \"{p}\" does not exist"));
                    } else {
                        error(&format!("could not access file \"{p}\": {}", m(&e)));
                    }
                    hint(
                        "This might mean you have a corrupted installation or identified the wrong directory with the invocation option -L.",
                    );
                    return Err(Fail);
                }
                Ok(md) if !md.is_file() => {
                    error(&format!("file \"{p}\" is not a regular file"));
                    hint(
                        "This might mean you have a corrupted installation or identified the wrong directory with the invocation option -L.",
                    );
                    return Err(Fail);
                }
                Ok(_) => {}
            }
        }
        Ok(f)
    }

    fn set_info_version(&mut self) {
        // "09.08.0007abc" from "9.8.7abc"; ours is "19.0"
        let mut it = PG_VERSION.split('.');
        let n = |s: Option<&str>| {
            s.map(|s| {
                s.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
            })
            .and_then(|d| d.parse::<u32>().ok())
            .unwrap_or(0)
        };
        let (major, minor, micro) = (n(it.next()), n(it.next()), n(it.next()));
        let letters: String = PG_VERSION
            .chars()
            .rev()
            .take_while(|c| !c.is_ascii_digit())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        self.infoversion = format!("{major:02}.{minor:02}.{micro:04}{letters}");
    }

    // ---- locale and encoding

    fn check_locale_name(&self, category: i32, locale: Option<&str>) -> Res<String> {
        if let Some(l) = locale.filter(|l| !l.is_ascii()) {
            return fatal(&format!(
                "locale name \"{l}\" contains non-ASCII characters"
            ));
        }
        let want = locale.unwrap_or("");
        match sys::with_locale(category, want, |r| r) {
            Some(canon) => {
                if !canon.is_ascii() {
                    return fatal(&format!(
                        "locale name \"{canon}\" contains non-ASCII characters"
                    ));
                }
                Ok(canon)
            }
            None if !want.is_empty() => {
                error(&format!("invalid locale name \"{want}\""));
                hint("If the locale name is specific to ICU, use --icu-locale.");
                Err(Fail)
            }
            None => fatal("invalid locale settings; check LANG and LC_* environment variables"),
        }
    }

    fn setlocales(&mut self) -> Res<()> {
        if let Some(l) = self.locale.clone() {
            for f in [
                &mut self.lc_ctype,
                &mut self.lc_collate,
                &mut self.lc_numeric,
                &mut self.lc_time,
                &mut self.lc_monetary,
                &mut self.lc_messages,
            ] {
                f.get_or_insert(l.clone());
            }
            if self.datlocale.is_none() && self.provider != Provider::Libc {
                self.datlocale = Some(l);
            }
        }
        self.lc_ctype = Some(self.check_locale_name(sys::LC_CTYPE, self.lc_ctype.as_deref())?);
        self.lc_collate =
            Some(self.check_locale_name(sys::LC_COLLATE, self.lc_collate.as_deref())?);
        self.lc_numeric =
            Some(self.check_locale_name(sys::LC_NUMERIC, self.lc_numeric.as_deref())?);
        self.lc_time = Some(self.check_locale_name(sys::LC_TIME, self.lc_time.as_deref())?);
        self.lc_monetary =
            Some(self.check_locale_name(sys::LC_MONETARY, self.lc_monetary.as_deref())?);
        self.lc_messages =
            Some(self.check_locale_name(sys::LC_MESSAGES, self.lc_messages.as_deref())?);
        if self.provider != Provider::Libc && self.datlocale.is_none() {
            return fatal(&format!(
                "locale must be specified if provider is {}",
                self.provider.name()
            ));
        }
        match self.provider {
            Provider::Builtin => {
                let d = self.datlocale.clone().unwrap_or_default();
                self.datlocale = Some(
                    match d.as_str() {
                        "C" => "C",
                        "C.UTF-8" | "C.UTF8" => "C.UTF-8",
                        "PG_UNICODE_FAST" => "PG_UNICODE_FAST",
                        _ => {
                            return fatal(&format!(
                                "invalid locale name \"{d}\" for builtin provider"
                            ));
                        }
                    }
                    .into(),
                );
            }
            Provider::Icu => {
                let d = self.datlocale.clone().unwrap_or_default();
                let tag = match uca::language_tag(&d) {
                    Ok(t) => t,
                    Err(e) => {
                        return fatal(&format!(
                            "could not convert locale name \"{d}\" to language tag: {e}"
                        ));
                    }
                };
                out(&format!(
                    "Using language tag \"{tag}\" for ICU locale \"{d}\".\n"
                ));
                // icu_validate_locale: a language ICU knows (the locales
                // CREATE COLLATION imports), and a collator that opens
                let lang = uca::language_of(&tag);
                let known = matches!(lang.as_str(), "" | "root" | "und")
                    || ICU_LOCALES
                        .lines()
                        .filter_map(|l| l.split('\t').next())
                        .any(|l| uca::language_of(l) == lang);
                if !known {
                    return fatal(&format!("locale \"{tag}\" has unknown language \"{lang}\""));
                }
                let opened = match &self.icu_rules {
                    Some(r) => uca::Collator::with_rules(&tag, r),
                    None => uca::Collator::open(&tag),
                };
                if let Err(e) = opened {
                    return fatal(&format!(
                        "could not open collator for locale \"{tag}\": {e}"
                    ));
                }
                self.datlocale = Some(tag);
            }
            Provider::Libc => {}
        }
        Ok(())
    }

    fn setup_locale_encoding(&mut self) -> Res<()> {
        self.setlocales()?;
        let g = |o: &Option<String>| o.clone().unwrap_or_default();
        let (ctype, collate) = (g(&self.lc_ctype), g(&self.lc_collate));
        let (time, numeric) = (g(&self.lc_time), g(&self.lc_numeric));
        let (monetary, messages) = (g(&self.lc_monetary), g(&self.lc_messages));
        if self.provider == Provider::Libc
            && [&collate, &time, &numeric, &monetary, &messages]
                .iter()
                .all(|l| **l == ctype)
            && self.datlocale.as_ref().is_none_or(|d| *d == ctype)
        {
            out(&format!(
                "The database cluster will be initialized with locale \"{ctype}\".\n"
            ));
        } else {
            out("The database cluster will be initialized with this locale configuration:\n");
            out(&format!("  locale provider:   {}\n", self.provider.name()));
            if self.provider != Provider::Libc {
                out(&format!("  default collation: {}\n", g(&self.datlocale)));
            }
            out(&format!(
                "  LC_COLLATE:  {collate}\n  LC_CTYPE:    {ctype}\n  LC_MESSAGES: {messages}\n  LC_MONETARY: {monetary}\n  LC_NUMERIC:  {numeric}\n  LC_TIME:     {time}\n"
            ));
        }
        match self.encoding.clone() {
            None => {
                let mut enc = encoding_from_locale(&ctype);
                if self.provider == Provider::Icu && enc == PG_SQL_ASCII {
                    enc = PG_UTF8;
                }
                if enc == -1 {
                    error(&format!(
                        "could not find suitable encoding for locale \"{ctype}\""
                    ));
                    hint("Rerun initdb with the -E option.");
                    try_help();
                    return Err(Fail);
                } else if !types::mb::valid_server_encoding(enc) {
                    error(&format!(
                        "locale \"{ctype}\" requires unsupported encoding \"{}\"",
                        types::mb::encoding_name(enc)
                    ));
                    detail(&format!(
                        "Encoding \"{}\" is not allowed as a server-side encoding.",
                        types::mb::encoding_name(enc)
                    ));
                    hint("Rerun initdb with a different locale selection.");
                    return Err(Fail);
                }
                self.encodingid = enc;
                out(&format!(
                    "The default database encoding has accordingly been set to \"{}\".\n",
                    types::mb::encoding_name(enc)
                ));
            }
            Some(name) => {
                let enc = types::mb::encoding_by_name(&name);
                if !types::mb::valid_server_encoding(enc) {
                    return fatal(&format!("\"{name}\" is not a valid server encoding name"));
                }
                self.encodingid = enc;
            }
        }
        for l in [&ctype, &collate] {
            let le = encoding_from_locale(l);
            if !(le == self.encodingid
                || le == PG_SQL_ASCII
                || le == -1
                || self.encodingid == PG_SQL_ASCII)
            {
                error("encoding mismatch");
                detail(&format!(
                    "The encoding you selected ({}) and the encoding that the selected locale uses ({}) do not match. This would lead to misbehavior in various character string processing functions.",
                    types::mb::encoding_name(self.encodingid),
                    types::mb::encoding_name(le)
                ));
                hint(
                    "Rerun initdb and either do not specify an encoding explicitly, or choose a matching combination.",
                );
                return Err(Fail);
            }
        }
        if self.provider == Provider::Builtin {
            let d = g(&self.datlocale);
            if (d == "C.UTF-8" || d == "PG_UNICODE_FAST") && self.encodingid != PG_UTF8 {
                return fatal(&format!(
                    "builtin provider locale \"{d}\" requires encoding \"UTF-8\""
                ));
            }
        }
        if self.provider == Provider::Icu && self.encodingid == PG_SQL_ASCII {
            error("encoding mismatch");
            detail(&format!(
                "The encoding you selected ({}) is not supported with the ICU provider.",
                types::mb::encoding_name(self.encodingid)
            ));
            hint(
                "Rerun initdb and either do not specify an encoding explicitly, or choose a matching combination.",
            );
            return Err(Fail);
        }
        Ok(())
    }

    fn setup_text_search(&mut self) {
        let ctype = self.lc_ctype.clone().unwrap_or_default();
        let matched = find_matching_ts_config(&ctype);
        match &self.default_ts_config {
            None => {
                self.default_ts_config = Some(match matched {
                    Some(c) => c.into(),
                    None => {
                        eprintln!(
                            "initdb: could not find suitable text search configuration for locale \"{ctype}\""
                        );
                        "simple".into()
                    }
                });
            }
            Some(c) => match matched {
                None => warning(&format!(
                    "suitable text search configuration for locale \"{ctype}\" is unknown"
                )),
                Some(w) if w != c => warning(&format!(
                    "specified text search configuration \"{c}\" might not match locale \"{ctype}\""
                )),
                _ => {}
            },
        }
        out(&format!(
            "The default text search configuration will be set to \"{}\".\n",
            self.default_ts_config.as_deref().unwrap_or("")
        ));
    }

    fn get_su_pwd(&mut self, file: &str) -> Res<()> {
        let content = match std::fs::read_to_string(file) {
            Ok(c) => c,
            Err(e) => {
                return fatal(&format!(
                    "could not open file \"{file}\" for reading: {}",
                    m(&e)
                ));
            }
        };
        let Some(first) = content.split_inclusive('\n').next() else {
            return fatal(&format!("password file \"{file}\" is empty"));
        };
        self.superuser_password = Some(first.trim_end_matches(['\n', '\r']).to_string());
        Ok(())
    }

    // ---- creating the cluster

    fn initialize_data_directory(&mut self, files: &Files) -> Res<()> {
        sys::set_umask(if self.group_access { 0o027 } else { 0o077 });
        self.create_data_directory()?;
        self.create_xlog_or_symlink()?;
        out("creating subdirectories ... ");
        for d in [
            "global",
            "pg_wal/archive_status",
            "pg_wal/summaries",
            "pg_commit_ts",
            "pg_dynshmem",
            "pg_notify",
            "pg_serial",
            "pg_snapshots",
            "pg_subtrans",
            "pg_twophase",
            "pg_multixact",
            "pg_multixact/members",
            "pg_multixact/offsets",
            "base",
            "base/1",
            "pg_replslot",
            "pg_tblspc",
            "pg_stat",
            "pg_stat_tmp",
            "pg_xact",
            "pg_logical",
            "pg_logical/snapshots",
            "pg_logical/mappings",
        ] {
            let p = self.path(d);
            if let Err(e) = std::fs::DirBuilder::new().mode(self.dir_mode()).create(&p) {
                return fatal(&format!("could not create directory \"{p}\": {}", m(&e)));
            }
        }
        self.check_ok()?;
        self.write_version_file(None)?;
        self.write_file("postgresql.conf", &[])?;
        self.test_config_settings()?;
        self.setup_config(files)?;
        self.bootstrap_template1(files)?;
        self.write_version_file(Some("base/1"))?;
        out("performing post-bootstrap initialization ... ");
        self.post_bootstrap(files)?;
        self.check_ok()
    }

    fn create_data_directory(&mut self) -> Res<()> {
        let pg = self.data().to_string();
        match check_dir(&pg) {
            0 => {
                out(&format!("creating directory {pg} ... "));
                if let Err(e) = std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(self.dir_mode())
                    .create(&pg)
                {
                    return fatal(&format!("could not create directory \"{pg}\": {}", m(&e)));
                }
                self.check_ok()?;
                self.made_new_pgdata = true;
            }
            1 => {
                out(&format!(
                    "fixing permissions on existing directory {pg} ... "
                ));
                if let Err(e) =
                    std::fs::set_permissions(&pg, std::fs::Permissions::from_mode(self.dir_mode()))
                {
                    return fatal(&format!(
                        "could not change permissions of directory \"{pg}\": {}",
                        m(&e)
                    ));
                }
                self.check_ok()?;
                self.found_existing_pgdata = true;
            }
            r @ 2..=4 => {
                error(&format!("directory \"{pg}\" exists but is not empty"));
                if r != 4 {
                    warn_on_mount_point(r);
                } else {
                    hint(&format!(
                        "If you want to create a new database system, either remove or empty the directory \"{pg}\" or run initdb with an argument other than \"{pg}\"."
                    ));
                }
                return Err(Fail);
            }
            _ => {
                return fatal(&format!(
                    "could not access directory \"{pg}\": {}",
                    access_err(&pg)
                ));
            }
        }
        Ok(())
    }

    fn create_xlog_or_symlink(&mut self) -> Res<()> {
        let loc = self.path("pg_wal");
        let Some(mut x) = self.xlog_dir.clone() else {
            return match std::fs::DirBuilder::new()
                .mode(self.dir_mode())
                .create(&loc)
            {
                Ok(()) => Ok(()),
                Err(e) => fatal(&format!("could not create directory \"{loc}\": {}", m(&e))),
            };
        };
        while x.len() > 1 && x.ends_with('/') {
            x.pop();
        }
        self.xlog_dir = Some(x.clone());
        if !x.starts_with('/') {
            return fatal("WAL directory location must be an absolute path");
        }
        match check_dir(&x) {
            0 => {
                out(&format!("creating directory {x} ... "));
                if let Err(e) = std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(self.dir_mode())
                    .create(&x)
                {
                    return fatal(&format!("could not create directory \"{x}\": {}", m(&e)));
                }
                self.check_ok()?;
                self.made_new_xlogdir = true;
            }
            1 => {
                out(&format!(
                    "fixing permissions on existing directory {x} ... "
                ));
                if let Err(e) =
                    std::fs::set_permissions(&x, std::fs::Permissions::from_mode(self.dir_mode()))
                {
                    return fatal(&format!(
                        "could not change permissions of directory \"{x}\": {}",
                        m(&e)
                    ));
                }
                self.check_ok()?;
                self.found_existing_xlogdir = true;
            }
            r @ 2..=4 => {
                error(&format!("directory \"{x}\" exists but is not empty"));
                if r != 4 {
                    warn_on_mount_point(r);
                } else {
                    hint(&format!(
                        "If you want to store the WAL there, either remove or empty the directory \"{x}\"."
                    ));
                }
                return Err(Fail);
            }
            _ => {
                return fatal(&format!(
                    "could not access directory \"{x}\": {}",
                    access_err(&x)
                ));
            }
        }
        if let Err(e) = std::os::unix::fs::symlink(&x, &loc) {
            return fatal(&format!(
                "could not create symbolic link \"{loc}\": {}",
                m(&e)
            ));
        }
        Ok(())
    }

    fn write_version_file(&self, extra: Option<&str>) -> Res<()> {
        let rel = match extra {
            Some(e) => format!("{e}/PG_VERSION"),
            None => "PG_VERSION".into(),
        };
        self.write_file(&rel, &[format!("{PG_MAJORVERSION}\n")])
    }

    /// Write a file under the data directory, mode 0600 (0640 with -g).
    fn write_file(&self, rel: &str, lines: &[String]) -> Res<()> {
        let p = self.path(rel);
        let mut f = match std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(self.file_mode())
            .open(&p)
        {
            Ok(f) => f,
            Err(e) => {
                return fatal(&format!(
                    "could not open file \"{p}\" for writing: {}",
                    m(&e)
                ));
            }
        };
        for l in lines {
            if let Err(e) = f.write_all(l.as_bytes()) {
                return fatal(&format!("could not write file \"{p}\": {}", m(&e)));
            }
        }
        if let Err(e) =
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(self.file_mode()))
        {
            return fatal(&format!(
                "could not change permissions of \"{p}\": {}",
                m(&e)
            ));
        }
        Ok(())
    }

    /// `test_config_settings`: the first trial of stock's loops passes with
    /// our server (no shared memory to run out of).
    fn test_config_settings(&mut self) -> Res<()> {
        out("selecting dynamic shared memory implementation ... ");
        self.dsm = "posix"; // ponytail: no shm_open probe; ours doesn't use shared memory
        out(&format!("{}\n", self.dsm));
        out("selecting default \"max_connections\" ... ");
        let (conns, slots, buffs) = (100, 100 / 6, 100 * 10);
        if !self.test_specific_config_settings(conns, slots, buffs) {
            return fatal(
                "the server rejects the default settings; run it with --check to see why",
            );
        }
        self.n_connections = conns;
        self.n_av_slots = slots;
        out(&format!("{conns}\n"));
        out("selecting default \"shared_buffers\" ... ");
        let buffs = 16384; // trial_bufs[0] * 8192 / BLCKSZ
        if !self.test_specific_config_settings(conns, slots, buffs) {
            return fatal(
                "the server rejects the default shared_buffers; run it with --check to see why",
            );
        }
        self.n_buffers = buffs;
        out(&format!("{}\n", pretty_buffers(buffs)));
        out("selecting default time zone ... ");
        self.default_timezone = select_default_timezone(self.share_path.as_deref().unwrap_or(""));
        out(&format!(
            "{}\n",
            self.default_timezone.as_deref().unwrap_or("GMT")
        ));
        Ok(())
    }

    fn test_specific_config_settings(&self, conns: u32, slots: u32, buffs: u32) -> bool {
        let mut c = Command::new(&self.backend_exec);
        // the child server reads PGDATA from the environment (initdb.c setenv)
        c.env("PGDATA", self.pg_data.as_deref().unwrap_or_default());
        c.arg("--check")
            .args(BOOT_OPTIONS.split(' '))
            .args(self.extra_options.split_whitespace())
            .args([
                "-c".into(),
                format!("max_connections={conns}"),
                "-c".into(),
                format!("autovacuum_worker_slots={slots}"),
                "-c".into(),
                format!("shared_buffers={buffs}"),
                "-c".into(),
                format!("dynamic_shared_memory_type={}", self.dsm),
            ]);
        for (n, v) in &self.extra_gucs {
            c.arg("-c").arg(format!("{n}={v}"));
        }
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c.status().is_ok_and(|s| s.success())
    }

    fn pretty_wal_size(&self, segs: u32) -> String {
        let sz = self.wal_segment_size_mb * segs;
        if sz.is_multiple_of(1024) {
            format!("{}GB", sz / 1024)
        } else {
            format!("{sz}MB")
        }
    }

    fn setup_config(&mut self, f: &Files) -> Res<()> {
        out("creating configuration files ... ");
        let mut conf = readfile(&f.conf)?;
        let c = &mut conf;
        replace_guc_value(c, "max_connections", &self.n_connections.to_string(), false);
        replace_guc_value(
            c,
            "autovacuum_worker_slots",
            &self.n_av_slots.to_string(),
            false,
        );
        replace_guc_value(c, "shared_buffers", &pretty_buffers(self.n_buffers), false);
        let g = |o: &Option<String>| o.clone().unwrap_or_default();
        replace_guc_value(c, "lc_messages", &g(&self.lc_messages), false);
        replace_guc_value(c, "lc_monetary", &g(&self.lc_monetary), false);
        replace_guc_value(c, "lc_numeric", &g(&self.lc_numeric), false);
        replace_guc_value(c, "lc_time", &g(&self.lc_time), false);
        let order = match locale_date_order(&g(&self.lc_time)) {
            DateOrder::Ymd => "iso, ymd",
            DateOrder::Dmy => "iso, dmy",
            DateOrder::Mdy => "iso, mdy",
        };
        replace_guc_value(c, "datestyle", order, false);
        replace_guc_value(
            c,
            "default_text_search_config",
            &format!("pg_catalog.{}", g(&self.default_ts_config)),
            false,
        );
        if let Some(tz) = &self.default_timezone {
            replace_guc_value(c, "timezone", tz, false);
            replace_guc_value(c, "log_timezone", tz, false);
        }
        replace_guc_value(c, "dynamic_shared_memory_type", self.dsm, false);
        replace_guc_value(
            c,
            "min_wal_size",
            &self.pretty_wal_size(DEFAULT_MIN_WAL_SEGS),
            false,
        );
        replace_guc_value(
            c,
            "max_wal_size",
            &self.pretty_wal_size(DEFAULT_MAX_WAL_SEGS),
            false,
        );
        // the true compile-time defaults, kept commented
        replace_guc_value(c, "unix_socket_directories", "/tmp", true);
        replace_guc_value(c, "port", "5432", true);
        if cfg!(target_os = "linux") {
            // HAVE_SYNC_FILE_RANGE: DEFAULT_BGWRITER_FLUSH_AFTER 64, DEFAULT_CHECKPOINT_FLUSH_AFTER 32
            replace_guc_value(c, "bgwriter_flush_after", "512kB", true);
            replace_guc_value(c, "checkpoint_flush_after", "256kB", true);
        }
        if self.group_access {
            replace_guc_value(c, "log_file_mode", "0640", false);
        }
        replace_guc_value(c, "default_toast_compression", "lz4", true);
        for (n, v) in &self.extra_gucs {
            replace_guc_value(c, n, v, false);
        }
        self.write_file("postgresql.conf", &conf)?;
        self.write_file(
            "postgresql.auto.conf",
            &[
                "# Do not edit this file manually!\n".into(),
                "# It will be overwritten by the ALTER SYSTEM command.\n".into(),
            ],
        )?;

        let mut hba = readfile(&f.hba)?;
        replace_token(&mut hba, "@authmethodhost@", &self.host_auth());
        replace_token(&mut hba, "@authmethodlocal@", &self.local_auth());
        let comment = if self.local_auth() == "trust" || self.host_auth() == "trust" {
            AUTHTRUST_WARNING
        } else {
            ""
        };
        replace_token(&mut hba, "@authcomment@", comment);
        self.write_file("pg_hba.conf", &hba)?;
        self.write_file("pg_ident.conf", &readfile(&f.ident)?)?;
        self.write_file("pg_hosts.conf", &readfile(&f.hosts)?)?;
        self.check_ok()
    }

    fn bootstrap_template1(&self, f: &Files) -> Res<()> {
        out("running bootstrap script ... ");
        let mut bki = readfile(&f.bki)?;
        let header = format!("# PostgreSQL {PG_MAJORVERSION}\n");
        if bki.first() != Some(&header) {
            error(&format!(
                "input file \"{}\" does not belong to PostgreSQL {PG_VERSION}",
                f.bki
            ));
            hint("Specify the correct path using the option -L.");
            return Err(Fail);
        }
        let g = |o: &Option<String>| o.clone().unwrap_or_default();
        let b = &mut bki;
        replace_token(b, "NAMEDATALEN", &NAMEDATALEN.to_string());
        replace_token(b, "SIZEOF_POINTER", "8");
        replace_token(b, "ALIGNOF_POINTER", "d");
        replace_token(
            b,
            "POSTGRES",
            &escape_quotes_bki(self.username.as_deref().unwrap_or("")),
        );
        replace_token(b, "ENCODING", &self.encodingid.to_string());
        replace_token(b, "LC_COLLATE", &escape_quotes_bki(&g(&self.lc_collate)));
        replace_token(b, "LC_CTYPE", &escape_quotes_bki(&g(&self.lc_ctype)));
        replace_token(
            b,
            "DATLOCALE",
            &self
                .datlocale
                .as_deref()
                .map_or("_null_".into(), escape_quotes_bki),
        );
        replace_token(
            b,
            "ICU_RULES",
            &self
                .icu_rules
                .as_deref()
                .map_or("_null_".into(), escape_quotes_bki),
        );
        replace_token(b, "LOCALE_PROVIDER", &self.provider.code().to_string());
        let mut cmd = Command::new(&self.backend_exec);
        // the child server reads PGDATA from the environment (initdb.c setenv)
        cmd.env("PGDATA", self.pg_data.as_deref().unwrap_or_default());
        cmd.arg("--boot")
            .args(BOOT_OPTIONS.split(' '))
            .args(self.extra_options.split_whitespace())
            .args(["-X", &(self.wal_segment_size_mb * 1024 * 1024).to_string()]);
        if self.data_checksums {
            cmd.arg("-k");
        }
        if self.debug {
            cmd.args(["-d", "5"]);
        }
        cmd.env_remove("PGCLIENTENCODING");
        run_child(cmd, &bki.concat())?;
        self.check_ok()
    }

    /// The SQL run in `postgres --single template1`, in initdb.c's order.
    fn post_bootstrap(&self, f: &Files) -> Res<()> {
        let user = self.username.as_deref().unwrap_or("");
        let mut s = String::new();
        // setup_auth
        s += "REVOKE ALL ON pg_authid FROM public;\n\n";
        if let Some(pw) = &self.superuser_password {
            let _ = write!(
                s,
                "ALTER USER \"{user}\" WITH PASSWORD E'{}';\n\n",
                escape_quotes(pw)
            );
        }
        let run_file = |s: &mut String, p: &str| -> Res<()> {
            s.push_str(&readfile(p)?.concat());
            s.push_str("\n\n");
            Ok(())
        };
        run_file(&mut s, &f.system_constraints)?;
        run_file(&mut s, &f.system_functions)?;
        // setup_depend
        s += "SELECT pg_stop_making_pinned_objects();\n\n";
        run_file(&mut s, &f.system_views)?;
        // setup_description
        s += "WITH funcdescs AS ( SELECT p.oid as p_oid, o.oid as o_oid, oprname FROM pg_proc p JOIN pg_operator o ON oprcode = p.oid ) INSERT INTO pg_description   SELECT p_oid, 'pg_proc'::regclass, 0,     'implementation of ' || oprname || ' operator'   FROM funcdescs   WHERE NOT EXISTS (SELECT 1 FROM pg_description    WHERE objoid = p_oid AND classoid = 'pg_proc'::regclass)   AND NOT EXISTS (SELECT 1 FROM pg_description    WHERE objoid = o_oid AND classoid = 'pg_operator'::regclass         AND description LIKE 'deprecated%');\n\n";
        // setup_collation
        s += "UPDATE pg_collation SET collversion = pg_collation_actual_version(oid) WHERE collname = 'unicode';\n\n";
        s += "SELECT pg_import_system_collations('pg_catalog');\n\n";
        run_file(&mut s, &f.dictionary)?;
        self.setup_privileges(&mut s, user);
        // setup_schema
        run_file(&mut s, &f.info_schema)?;
        let _ = write!(
            s,
            "UPDATE information_schema.sql_implementation_info   SET character_value = '{}'   WHERE implementation_info_name = 'DBMS VERSION';\n\n",
            self.infoversion
        );
        let _ = write!(
            s,
            "COPY information_schema.sql_features   (feature_id, feature_name, sub_feature_id,   sub_feature_name, is_supported, comments)  FROM E'{}';\n\n",
            escape_quotes(&f.features)
        );
        // load_plpgsql, vacuum_db
        s += "CREATE EXTENSION plpgsql;\n\n";
        s += "ANALYZE;\n\nVACUUM FREEZE;\n\n";
        // make_template0
        let _ = write!(
            s,
            "CREATE DATABASE template0 IS_TEMPLATE = true ALLOW_CONNECTIONS = false OID = {TEMPLATE0_DB_OID} STRATEGY = file_copy;\n\n"
        );
        s += "UPDATE pg_database SET datcollversion = NULL WHERE datname = 'template0';\n\n";
        s += "UPDATE pg_database SET datcollversion = pg_database_collation_actual_version(oid) WHERE datname = 'template1';\n\n";
        s += "REVOKE CREATE,TEMPORARY ON DATABASE template1 FROM public;\n\n";
        s += "REVOKE CREATE,TEMPORARY ON DATABASE template0 FROM public;\n\n";
        s += "COMMENT ON DATABASE template0 IS 'unmodifiable empty database';\n\n";
        s += "VACUUM pg_database;\n\n";
        // make_postgres
        let _ = write!(
            s,
            "CREATE DATABASE postgres OID = {POSTGRES_DB_OID} STRATEGY = file_copy;\n\n"
        );
        s += "COMMENT ON DATABASE postgres IS 'default administrative connection database';\n\n";

        let mut cmd = Command::new(&self.backend_exec);
        // the child server reads PGDATA from the environment (initdb.c setenv)
        cmd.env("PGDATA", self.pg_data.as_deref().unwrap_or_default());
        cmd.args(BACKEND_OPTIONS.split(' '))
            .args(self.extra_options.split_whitespace())
            .arg("template1");
        cmd.stdout(Stdio::null());
        run_child(cmd, &s)
    }

    fn setup_privileges(&self, s: &mut String, user: &str) {
        let kinds = "relkind IN ('r', 'v', 'm', 'S')";
        let _ = write!(
            s,
            "UPDATE pg_class   SET relacl = (SELECT array_agg(a.acl) FROM  (SELECT E'=r/\"{}\"' as acl   UNION SELECT unnest(pg_catalog.acldefault(    CASE WHEN relkind = 'S' THEN 's'          ELSE 'r' END::\"char\",10::oid)) ) as a)   WHERE {kinds}  AND relacl IS NULL;\n\n",
            escape_quotes(user)
        );
        s.push_str("GRANT USAGE ON SCHEMA pg_catalog, public TO PUBLIC;\n\n");
        s.push_str("REVOKE ALL ON pg_largeobject FROM PUBLIC;\n\n");
        let ins = "INSERT INTO pg_init_privs   (objoid, classoid, objsubid, initprivs, privtype)";
        let _ = write!(
            s,
            "{ins}    SELECT        oid,        (SELECT oid FROM pg_class WHERE relname = 'pg_class'),        0,        relacl,        'i'    FROM        pg_class    WHERE        relacl IS NOT NULL        AND relkind IN ('r', 'v', 'm', 'S');\n\n"
        );
        let _ = write!(
            s,
            "{ins}    SELECT        pg_class.oid,        (SELECT oid FROM pg_class WHERE relname = 'pg_class'),        pg_attribute.attnum,        pg_attribute.attacl,        'i'    FROM        pg_class        JOIN pg_attribute ON (pg_class.oid = pg_attribute.attrelid)    WHERE        pg_attribute.attacl IS NOT NULL        AND pg_class.relkind IN ('r', 'v', 'm', 'S');\n\n"
        );
        for (cat, col, rel) in [
            ("pg_proc", "proacl", "pg_proc"),
            ("pg_type", "typacl", "pg_type"),
            ("pg_language", "lanacl", "pg_language"),
            (
                "pg_largeobject_metadata",
                "lomacl",
                "pg_largeobject_metadata",
            ),
            ("pg_namespace", "nspacl", "pg_namespace"),
            (
                "pg_foreign_data_wrapper",
                "fdwacl",
                "pg_foreign_data_wrapper",
            ),
            ("pg_foreign_server", "srvacl", "pg_foreign_server"),
        ] {
            let _ = write!(
                s,
                "{ins}    SELECT        oid,        (SELECT oid FROM pg_class WHERE relname = '{rel}'),        0,        {col},        'i'    FROM        {cat}    WHERE        {col} IS NOT NULL;\n\n"
            );
        }
    }

    // ---- syncing

    fn sync_pgdata(&self) -> Res<()> {
        // follows the pg_wal symlink like stock; --no-sync-data-files skips
        // the files below base/ (directories are still synced)
        fn walk(p: &Path, files: bool, out: &mut Vec<String>) {
            let Ok(md) = std::fs::metadata(p) else { return };
            if md.is_dir() {
                if let Ok(rd) = std::fs::read_dir(p) {
                    for e in rd.flatten() {
                        walk(&e.path(), files, out);
                    }
                }
                let _ = std::fs::File::open(p).and_then(|f| f.sync_all());
            } else if (files || !p.to_string_lossy().contains("/base/"))
                && let Err(e) = std::fs::File::open(p).and_then(|f| f.sync_all())
            {
                {
                    out.push(format!(
                        "could not fsync file \"{}\": {}",
                        p.display(),
                        m(&e)
                    ));
                }
            }
        }
        let mut errs = vec![];
        walk(Path::new(self.data()), self.sync_data_files, &mut errs);
        if let Some(e) = errs.first() {
            return fatal(e);
        }
        Ok(())
    }
}

struct Files {
    bki: String,
    hba: String,
    ident: String,
    hosts: String,
    conf: String,
    dictionary: String,
    info_schema: String,
    features: String,
    system_constraints: String,
    system_functions: String,
    system_views: String,
}

fn warn_failed(s: &str) {
    error(s);
}

fn shell_quote(s: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_-+=,./:@".contains(c);
    if !s.is_empty() && s.chars().all(safe) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn pretty_buffers(n: u32) -> String {
    // BLCKSZ 8192
    if (n * 8).is_multiple_of(1024) {
        format!("{}MB", n * 8 / 1024)
    } else {
        format!("{}kB", n * 8)
    }
}

/// `get_id`: the effective user, never root.
fn get_id() -> Res<String> {
    let id = |flag: &str| {
        Command::new("id")
            .arg(flag)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    if id("-u").as_deref() == Some("0") {
        error("cannot be run as root");
        hint(
            "Please log in (using, e.g., \"su\") as the (unprivileged) user that will own the server process.",
        );
        return Err(Fail);
    }
    match id("-un") {
        Some(n) => Ok(n),
        None => fatal("could not look up effective user ID"),
    }
}

/// `pg_check_dir`: 0 missing, 1 empty, 2 only dot files, 3 has lost+found,
/// 4 other contents, -1 trouble.
fn check_dir(p: &str) -> i32 {
    let rd = match std::fs::read_dir(p) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return 0,
        Err(_) => return -1,
    };
    let mut r = 1;
    for e in rd.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n == "." || n == ".." {
            continue;
        }
        if n.starts_with('.') {
            r = 2;
        } else if n == "lost+found" {
            r = 3;
        } else {
            return 4;
        }
    }
    r
}

fn access_err(p: &str) -> String {
    std::fs::read_dir(p)
        .err()
        .map_or("unknown error".into(), |e| m(&e))
}

fn warn_on_mount_point(r: i32) {
    if r == 2 {
        detail("It contains a dot-file or dot-directory, perhaps due to it being a mount point.");
    } else if r == 3 {
        detail("It contains a lost+found directory, perhaps due to it being a mount point.");
    }
    hint(
        "Using a mount point directly as the data directory is not recommended.\nCreate a subdirectory under the mount point.",
    );
}

fn readfile(p: &str) -> Res<Vec<String>> {
    let mut s = String::new();
    match std::fs::File::open(p) {
        Ok(mut f) => {
            if let Err(e) = f.read_to_string(&mut s) {
                return fatal(&format!("could not read file \"{p}\": {}", m(&e)));
            }
        }
        Err(e) => {
            return fatal(&format!(
                "could not open file \"{p}\" for reading: {}",
                m(&e)
            ));
        }
    }
    Ok(s.split_inclusive('\n').map(String::from).collect())
}

/// Feed `input` to the child's stdin and wait (initdb's PG_CMD_OPEN..CLOSE).
fn run_child(mut cmd: Command, input: &str) -> Res<()> {
    cmd.stdin(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return fatal(&format!(
                "could not execute command \"{}\": {}",
                cmd.get_program().to_string_lossy(),
                m(&e)
            ));
        }
    };
    let mut stdin = child.stdin.take();
    // the child may exit early (a failed command): ignore the broken pipe
    let write_err = stdin
        .as_mut()
        .map(|w| w.write_all(input.as_bytes()).and_then(|_| w.flush()));
    drop(stdin);
    let st = match child.wait() {
        Ok(s) => s,
        Err(e) => return fatal(&format!("could not wait for child process: {}", m(&e))),
    };
    use std::os::unix::process::ExitStatusExt;
    if let Some(sig) = st.signal() {
        error(&format!("child process was terminated by signal {sig}"));
        return Err(Fail);
    }
    match st.code() {
        Some(0) => {
            if let Some(Err(e)) = write_err {
                out(&format!("could not write to child process: {}\n", m(&e)));
                return Err(Fail);
            }
            Ok(())
        }
        Some(c) => {
            error(&format!("child process exited with exit code {c}"));
            Err(Fail)
        }
        None => Err(Fail),
    }
}

/// `pg_get_encoding_from_locale(locale, true)`: C and POSIX allow any
/// encoding; else the locale's codeset; -1 if unknown.
fn encoding_from_locale(locale: &str) -> i32 {
    if locale.is_empty() || locale == "C" || locale == "POSIX" {
        return PG_SQL_ASCII;
    }
    let codeset = sys::with_locale(sys::LC_CTYPE, locale, |ok| ok.map(|_| sys::codeset()));
    match codeset.as_deref() {
        None | Some("") => -1,
        Some("US-ASCII" | "ANSI_X3.4-1968" | "646") => PG_SQL_ASCII,
        Some(c) => types::mb::encoding_by_name(c),
    }
}

enum DateOrder {
    Ymd,
    Dmy,
    Mdy,
}

/// `locale_date_order`: the order of year, month and day in the locale's
/// `%x` (from `D_FMT`).
fn locale_date_order(locale: &str) -> DateOrder {
    let fmt = sys::with_locale(sys::LC_TIME, locale, |ok| ok.map(|_| sys::date_format()))
        .unwrap_or_default();
    let fmt = fmt.replace("%D", "%m/%d/%y").replace("%F", "%Y-%m-%d");
    let b = fmt.as_bytes();
    let at = |cs: &[u8]| {
        (0..b.len().saturating_sub(1)).find(|&j| b[j] == b'%' && cs.contains(&b[j + 1]))
    };
    let (m, d, y) = (at(b"mbB"), at(b"de"), at(b"yY"));
    let (Some(m), Some(d), Some(y)) = (m, d, y) else {
        return DateOrder::Mdy;
    };
    if y < m && m < d {
        DateOrder::Ymd
    } else if d < m {
        DateOrder::Dmy
    } else {
        DateOrder::Mdy
    }
}

const TSEARCH_CONFIGS: &[(&str, &str)] = &[
    ("arabic", "ar"),
    ("arabic", "Arabic"),
    ("armenian", "hy"),
    ("armenian", "Armenian"),
    ("basque", "eu"),
    ("basque", "Basque"),
    ("catalan", "ca"),
    ("catalan", "Catalan"),
    ("danish", "da"),
    ("danish", "Danish"),
    ("dutch", "nl"),
    ("dutch", "Dutch"),
    ("english", "C"),
    ("english", "POSIX"),
    ("english", "en"),
    ("english", "English"),
    ("estonian", "et"),
    ("estonian", "Estonian"),
    ("finnish", "fi"),
    ("finnish", "Finnish"),
    ("french", "fr"),
    ("french", "French"),
    ("german", "de"),
    ("german", "German"),
    ("greek", "el"),
    ("greek", "Greek"),
    ("hindi", "hi"),
    ("hindi", "Hindi"),
    ("hungarian", "hu"),
    ("hungarian", "Hungarian"),
    ("indonesian", "id"),
    ("indonesian", "Indonesian"),
    ("irish", "ga"),
    ("irish", "Irish"),
    ("italian", "it"),
    ("italian", "Italian"),
    ("lithuanian", "lt"),
    ("lithuanian", "Lithuanian"),
    ("nepali", "ne"),
    ("nepali", "Nepali"),
    ("norwegian", "no"),
    ("norwegian", "Norwegian"),
    ("polish", "pl"),
    ("polish", "Polish"),
    ("portuguese", "pt"),
    ("portuguese", "Portuguese"),
    ("romanian", "ro"),
    ("russian", "ru"),
    ("russian", "Russian"),
    ("serbian", "sr"),
    ("serbian", "Serbian"),
    ("spanish", "es"),
    ("spanish", "Spanish"),
    ("swedish", "sv"),
    ("swedish", "Swedish"),
    ("tamil", "ta"),
    ("tamil", "Tamil"),
    ("turkish", "tr"),
    ("turkish", "Turkish"),
    ("yiddish", "yi"),
    ("yiddish", "Yiddish"),
];

/// `find_matching_ts_config`: by the language part of lc_ctype.
fn find_matching_ts_config(lc_ctype: &str) -> Option<&'static str> {
    let lang: &str = lc_ctype.split(['_', '-', '.', '@']).next().unwrap_or("");
    TSEARCH_CONFIGS
        .iter()
        .find(|(_, l)| l.eq_ignore_ascii_case(lang))
        .map(|(c, _)| *c)
}

/// `select_default_timezone`: TZ if it names a zone of the share
/// directory, else where /etc/localtime points.
// ponytail: stock also matches the C library's local time against every zone
// when neither names one; we fall back to GMT then.
fn select_default_timezone(share: &str) -> Option<String> {
    let zones = Path::new(share).join("timezone");
    let known = |n: &str| !n.is_empty() && !n.contains("..") && zones.join(n).is_file();
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim_start_matches(':');
        if known(tz) {
            return Some(tz.into());
        }
    }
    let target = std::fs::read_link("/etc/localtime").ok()?;
    let t = target.to_string_lossy();
    let name = t.rsplit_once("zoneinfo/")?.1;
    known(name).then(|| name.to_string())
}
