//! The standard server options tools call: `-V`, `--help`, `--describe-config`,
//! `--check` and `-C name` (matches src/backend/main/main.c, help_config.c
//! GucInfoMain, postmaster.c's output_config_variable).

use errors::{PgError, Severity, error, sqlstate};
use guc::{Context, Guc, Kind, Source};
use std::path::Path;

fn progname() -> String {
    std::env::args()
        .next()
        .and_then(|a| {
            Path::new(&a)
                .file_name()
                .map(|n| n.to_string_lossy().into())
        })
        .unwrap_or_else(|| "postgres".into())
}

/// The modes main.c answers before doing anything else. `Some(exit code)`
/// when `args` (without argv[0]) was one of them.
pub fn early(args: &[String]) -> Option<i32> {
    match args.first().map(String::as_str)? {
        "--help" | "-?" => {
            print!("{}", help(&progname()));
            Some(0)
        }
        // PG_BACKEND_VERSIONSTR: initdb and pg_ctl compare it with their own
        "--version" | "-V" => {
            println!("postgres (PostgreSQL) {}", Guc::new().str("server_version"));
            Some(0)
        }
        "--describe-config" => {
            describe_config();
            Some(0)
        }
        _ => None,
    }
}

fn help(p: &str) -> String {
    format!(
        "{p} is the PostgreSQL server.

Usage:
  {p} [OPTION]...

Options:
  -B NBUFFERS        number of shared buffers
  -c NAME=VALUE      set run-time parameter
  -C NAME            print value of run-time parameter, then exit
  -d 1-5             debugging level
  -D DATADIR         database directory
  -e                 use European date input format (DMY)
  -F                 turn fsync off
  -h HOSTNAME        host name or IP address to listen on
  -i                 enable TCP/IP connections (deprecated)
  -k DIRECTORY       Unix-domain socket location
  -l                 enable SSL connections
  -N MAX-CONNECT     maximum number of allowed connections
  -p PORT            port number to listen on
  -s                 show statistics after each query
  -S WORK-MEM        set amount of memory for sorts (in kB)
  -V, --version      output version information, then exit
  --NAME=VALUE       set run-time parameter
  --describe-config  describe configuration parameters, then exit
  -?, --help         show this help, then exit

Developer options:
  -f s|i|o|b|t|n|m|h forbid use of some plan types
  -O                 allow system table structure changes
  -P                 disable system indexes
  -t pa|pl|ex        show timings after each query
  -T                 send SIGABRT to all backend processes if one dies
  -W NUM             wait NUM seconds to allow attach from a debugger

Options for single-user mode:
  --single           selects single-user mode (must be first argument)
  DBNAME             database name (defaults to user name)
  -d 0-5             override debugging level
  -E                 echo statement before execution
  -j                 do not use newline as interactive query delimiter
  -r FILENAME        send stdout and stderr to given file

Options for bootstrapping mode:
  --boot             selects bootstrapping mode (must be first argument)
  --check            selects check mode (must be first argument)
  DBNAME             database name (mandatory argument in bootstrapping mode)
  -r FILENAME        send stdout and stderr to given file

Please read the documentation for the complete list of run-time
configuration settings and how to set them on the command line or in
the configuration file.

Report bugs to <pgsql-bugs@lists.postgresql.org>.
PostgreSQL home page: <https://www.postgresql.org/>
"
    )
}

/// `GucInfoMain`: one tab-separated line per parameter that may appear in
/// the configuration file.
fn describe_config() {
    use guc::{GUC_DISALLOW_IN_FILE, GUC_NO_SHOW_ALL, GUC_NOT_IN_SAMPLE};
    let mut out = String::new();
    for d in guc::DEFS {
        if d.flags & (GUC_NO_SHOW_ALL | GUC_NOT_IN_SAMPLE | GUC_DISALLOW_IN_FILE) != 0 {
            continue;
        }
        let g = |v: f64| errors::fmt_g(v, 6);
        let kind = match &d.kind {
            // stock prints reset_val, which is still 0 before InitializeGUCOptions
            Kind::Bool { .. } => "BOOLEAN\tFALSE\t\t\t".to_string(),
            Kind::Int { min, max, .. } => format!("INTEGER\t0\t{min}\t{max}\t"),
            Kind::Real { min, max, .. } => format!("REAL\t0\t{}\t{}\t", g(*min), g(*max)),
            Kind::Str { boot } => format!("STRING\t{}\t\t\t", boot.unwrap_or("")),
            Kind::Enum { boot, options } => {
                let name = options
                    .iter()
                    .find(|o| o.val == *boot)
                    .map_or("", |o| o.name);
                format!("ENUM\t{name}\t\t\t")
            }
        };
        out += &format!(
            "{}\t{}\t{}\t{}{}\t{}\n",
            d.name,
            d.context.name(),
            d.group,
            kind,
            d.short_desc,
            d.long_desc.unwrap_or("")
        );
    }
    print!("{out}");
}

/// `--check`: the bootstrap-mode options are parsed and the settings
/// validated; initdb uses it to find a max_connections/shared_buffers that
/// "fits" (we have no shared memory to run out of, so the first try does).
pub fn check(args: &[String]) -> Result<(), PgError> {
    let mut guc = Guc::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let Some(opt) = a.strip_prefix('-').and_then(|o| o.chars().next()) else {
            continue; // DBNAME
        };
        if !"BcdDrXk".contains(opt) {
            continue; // -F and friends
        }
        let v = match &a[2..] {
            "" if opt != 'k' => it.next().cloned().unwrap_or_default(),
            v => v.to_string(),
        };
        let set = |g: &mut Guc, n: &str, v: &str| {
            g.set(
                n,
                Some(v),
                Context::Postmaster,
                Source::Argv,
                guc::Action::Set,
            )
            .map(|_| ())
        };
        match opt {
            'c' => {
                let (n, v) = v.split_once('=').ok_or_else(|| {
                    error!(sqlstate::SYNTAX_ERROR, "-c %s requires a value", v.clone())
                })?;
                set(&mut guc, &n.replace('-', "_"), v)?;
            }
            'B' => set(&mut guc, "shared_buffers", &v)?,
            _ => {}
        }
    }
    Ok(())
}

/// `-C name`: print the value after reading the configuration files, exit.
pub fn print_config(args: Vec<String>, var: &str) -> Result<(), PgError> {
    let (data_dir, mut guc, _) = crate::parse_args(args.into_iter())?;
    guc.select_config_files(&data_dir, "ferrogres")?;
    let def = Guc::definition(var);
    // runtime-computed parameters come from the control file
    if def.is_some_and(|d| d.flags & guc::GUC_RUNTIME_COMPUTED != 0) {
        let smgr = storage::Smgr::new(&data_dir);
        if let Ok(c) = storage::control::ControlFile::read(&smgr) {
            crate::runtime_gucs(&mut guc, &data_dir, &c);
        }
    }
    let v = guc.get(var).ok_or_else(|| {
        let mut e = error!(
            sqlstate::UNDEFINED_OBJECT,
            "unrecognized configuration parameter \"%s\"",
            var.to_string()
        );
        e.severity = Severity::Fatal;
        e
    })?;
    println!("{v}");
    Ok(())
}
