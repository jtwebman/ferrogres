//! Compare with a stock Postgres 19 server: run stock `initdb` into a temp
//! dir, start stock `postgres` on it (unused port, private socket dir), and
//! check that loading the same config with this crate gives the same
//! SHOW ALL values, the same boot/min/max/enum values as pg_settings, and
//! the same SET/SHOW results for every option of every settable enum.
//!
//! Skipped (with a message) when the stock binaries aren't built
//! (`scripts/build-upstream.sh`). `PG_BIN` overrides their location.

use guc::{Action, Context, Guc, Kind, Source};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The stock install's bin dir. Missing binaries skip the test, except under
/// `FERRO_STRICT=1` / `CI=1` (set by scripts/check.sh), where they fail it.
fn bindir() -> Option<PathBuf> {
    let b = find_bindir().filter(|b| b.join("postgres").exists());
    if b.is_none()
        && (std::env::var_os("FERRO_STRICT").is_some() || std::env::var_os("CI").is_some())
    {
        panic!(
            "stock Postgres binaries not found (PG_BIN or scripts/build-upstream.sh), and FERRO_STRICT/CI is set"
        );
    }
    b
}

fn find_bindir() -> Option<PathBuf> {
    if let Ok(b) = std::env::var("PG_BIN") {
        return Some(b.into());
    }
    // build/ lives in the main checkout, shared by all worktrees.
    let out = Command::new("git")
        .args([
            "-C",
            env!("CARGO_MANIFEST_DIR"),
            "rev-parse",
            "--git-common-dir",
        ])
        .output()
        .ok()?;
    let common = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
    let common = if common.is_absolute() {
        common
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(common)
    };
    let b = common.parent()?.join("build/pg-install/bin");
    b.join("postgres").exists().then_some(b)
}

struct Server {
    bin: PathBuf,
    data: PathBuf,
    sock: PathBuf,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = Command::new(self.bin.join("pg_ctl"))
            .args([
                "-D",
                self.data.to_str().unwrap(),
                "-m",
                "immediate",
                "-w",
                "stop",
            ])
            .output();
        let _ = std::fs::remove_dir_all(&self.data);
        let _ = std::fs::remove_dir_all(&self.sock);
    }
}

const APPNAME: &str = "guc_test";

impl Server {
    /// psql -At with `\x1f` between fields; Err(stderr) on failure.
    fn psql(&self, sql: &str) -> Result<String, String> {
        let out = Command::new(self.bin.join("psql"))
            .args(["-X", "-At", "-F", "\x1f", "-h", self.sock.to_str().unwrap()])
            .args([
                "-p",
                &self.port.to_string(),
                "-U",
                "postgres",
                "-d",
                "postgres",
                "-c",
                sql,
            ])
            .env("PGAPPNAME", APPNAME)
            .env("PGCLIENTENCODING", "UTF8")
            .env_remove("PGDATESTYLE")
            .env_remove("PGTZ")
            .env_remove("PGOPTIONS")
            .output()
            .unwrap();
        if out.status.success() {
            Ok(String::from_utf8(out.stdout).unwrap())
        } else {
            Err(String::from_utf8(out.stderr).unwrap())
        }
    }

    fn rows(&self, sql: &str) -> Vec<Vec<String>> {
        self.psql(sql)
            .unwrap()
            .lines()
            .map(|l| l.split('\x1f').map(str::to_string).collect())
            .collect()
    }
}

fn start() -> Option<Server> {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return None;
    };
    let id = std::process::id();
    let data = std::env::temp_dir().join(format!("guc-stock-{id}"));
    // Unix socket paths must stay short (~104 bytes on macOS).
    let sock = PathBuf::from(format!("/tmp/guc-{id}"));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&sock).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let s = Server {
        bin,
        data,
        sock,
        port,
    };
    let st = Command::new(s.bin.join("initdb"))
        .args([
            "-D",
            s.data.to_str().unwrap(),
            "-U",
            "postgres",
            "--no-instructions",
        ])
        .output()
        .unwrap();
    assert!(
        st.status.success(),
        "initdb: {}",
        String::from_utf8_lossy(&st.stderr)
    );
    let opts = format!("-p {} -k {} -c listen_addresses=", s.port, s.sock.display());
    let st = Command::new(s.bin.join("pg_ctl"))
        .args(["-D", s.data.to_str().unwrap(), "-w", "-o", &opts])
        .args(["-l", s.data.join("log").to_str().unwrap(), "start"])
        .output()
        .unwrap();
    assert!(
        st.status.success(),
        "pg_ctl start: {}",
        String::from_utf8_lossy(&st.stderr)
    );
    Some(s)
}

/// Values that depend on the running server rather than on configuration:
/// computed at startup from shared memory sizing, pg_control, the platform
/// or the connection, or not yet modeled (see the crate docs).
const RUNTIME: &[&str] = &[
    "commit_timestamp_buffers",
    "data_checksums",
    "data_directory_mode",
    "huge_pages_status",
    "io_max_concurrency",
    "multixact_member_buffers",
    "multixact_offset_buffers",
    "notify_buffers",
    "num_os_semaphores",
    "serializable_buffers",
    "shared_memory_size",
    "shared_memory_size_in_huge_pages",
    "subtransaction_buffers",
    "transaction_buffers",
    "wal_buffers",
];

/// Our state after the same startup as the stock server and its psql backend.
fn ferro(s: &Server, encoding: &str) -> Guc {
    let mut g = Guc::new();
    for (k, v) in [
        ("port", s.port.to_string()),
        ("unix_socket_directories", s.sock.display().to_string()),
        ("listen_addresses", String::new()),
        ("ferrogres.allow_classical_crypto", "on".to_string()),
    ] {
        g.set(k, Some(&v), Context::Postmaster, Source::Argv, Action::Set)
            .unwrap();
    }
    g.select_config_files(&s.data, "postgres").unwrap();
    let opts = [
        ("application_name".to_string(), APPNAME.to_string()),
        ("client_encoding".to_string(), "UTF8".to_string()),
    ];
    let mut b = g.clone();
    b.start_backend("postgres", true, &opts, encoding).unwrap();
    b
}

#[test]
fn matches_stock_server() {
    let Some(s) = start() else { return };
    let enc = s.psql("show server_encoding").unwrap().trim().to_string();
    let mut g = ferro(&s, &enc);

    // SHOW ALL, every reported parameter and every other one not computed
    // at runtime.
    let stock = s.rows("show all");
    let ours: HashMap<String, String> = g
        .show_all(true)
        .into_iter()
        .map(|(n, v, _)| (n.to_string(), v))
        .collect();
    let mut diffs = Vec::new();
    for r in &stock {
        let (name, val, desc) = (&r[0], &r[1], &r[2]);
        let def = Guc::definition(name).unwrap_or_else(|| panic!("stock has {name}, we don't"));
        assert_eq!(def.short_desc, desc, "{name} description");
        if RUNTIME.contains(&name.as_str()) && def.flags & guc::GUC_REPORT == 0 {
            continue;
        }
        if ours.get(name) != Some(val) {
            diffs.push(format!("{name}: stock {val:?}, ours {:?}", ours.get(name)));
        }
    }
    assert_eq!(stock.len(), ours.len(), "SHOW ALL row count");
    assert!(diffs.is_empty(), "SHOW differences:\n{}", diffs.join("\n"));
    // Reported parameters, as sent in ParameterStatus.
    for (name, val) in g.clone().begin_reporting() {
        assert_eq!(
            s.psql(&format!("show \"{name}\"")).unwrap().trim(),
            val,
            "{name}"
        );
    }

    // Static parts of pg_settings: unit, boot/min/max, enum values, context.
    let fmt = |v: f64| errors::fmt_g(v, 6);
    for r in s.rows(
        "select name, coalesce(unit,''), vartype, context, coalesce(boot_val,''), \
         coalesce(min_val,''), coalesce(max_val,''), coalesce(enumvals::text,'') from pg_settings",
    ) {
        let def = Guc::definition(&r[0]).unwrap();
        let (ty, boot, min, max, enums) = match &def.kind {
            Kind::Bool { boot } => (
                "bool",
                (if *boot { "on" } else { "off" }).to_string(),
                "".into(),
                "".into(),
                "".into(),
            ),
            Kind::Int { boot, min, max } => (
                "integer",
                boot.to_string(),
                min.to_string(),
                max.to_string(),
                "".into(),
            ),
            Kind::Real { boot, min, max } => ("real", fmt(*boot), fmt(*min), fmt(*max), "".into()),
            Kind::Str { boot } => (
                "string",
                boot.unwrap_or("").to_string(),
                "".into(),
                "".into(),
                "".into(),
            ),
            Kind::Enum { boot, options } => {
                let shown: Vec<String> = options
                    .iter()
                    .filter(|o| !o.hidden)
                    .map(|o| {
                        if o.name.is_empty() || o.name.contains(' ') {
                            format!("\"{}\"", o.name)
                        } else {
                            o.name.into()
                        }
                    })
                    .collect();
                (
                    "enum",
                    options[*boot as usize].name.to_string(),
                    "".into(),
                    "".into(),
                    format!("{{{}}}", shown.join(",")),
                )
            }
        };
        // with ferrogres.allow_classical_crypto (set in `ferro`) the TLS
        // boot values are stock's, which the static definition doesn't know
        let boot = match r[0].as_str() {
            "ssl_groups" => "X25519:prime256v1".to_string(),
            "ssl_min_protocol_version" => "TLSv1.2".to_string(),
            _ => boot,
        };
        let ours = vec![
            r[0].clone(),
            guc::unit_name(def.flags).unwrap_or("").to_string(),
            ty.to_string(),
            def.context.name().to_string(),
            boot,
            min,
            max,
            enums,
        ];
        assert_eq!(ours, r, "pg_settings row for {}", r[0]);
    }

    // SET/SHOW every option of every enum a superuser can SET.
    for r in s.rows("select name, enumvals::text from pg_settings where vartype = 'enum' and context in ('user', 'superuser')") {
        let Some(Kind::Enum { options, .. }) = Guc::definition(&r[0]).map(|d| &d.kind) else { panic!() };
        for o in options.iter() {
            let sql = format!("set \"{}\" = '{}'; show \"{}\"", r[0], o.name, r[0]);
            let stock = match s.psql(&sql) {
                Ok(v) => v.trim().lines().last().unwrap_or("").to_string(),
                Err(e) => e.lines().next().unwrap_or("").to_string(),
            };
            let mut t = g.clone();
            let mine = match t.set(&r[0], Some(o.name), Context::Suset, Source::Session, Action::Set) {
                Ok(_) => t.show(&r[0]).unwrap().1,
                Err(e) => format!("ERROR:  {}", e.message.render()),
            };
            assert_eq!(mine, stock, "SET {} = '{}'", r[0], o.name);
        }
    }

    // A sample of unit parsing and display through the real server.
    for (name, v) in [
        ("work_mem", "1536kB"),
        ("work_mem", "1.5MB"),
        ("work_mem", "0x40"),
        ("work_mem", "1e5"),
        ("work_mem", "2GB"),
        ("statement_timeout", "90s"),
        ("statement_timeout", "1.5h"),
        ("statement_timeout", "100us"),
        ("vacuum_cost_delay", "0.5"),
        ("vacuum_cost_delay", "1.25ms"),
        ("temp_buffers", "100MB"),
        ("seq_page_cost", "1e-3"),
        ("seq_page_cost", "12345678"),
        ("cursor_tuple_fraction", "2"),
        ("work_mem", "1 TB"),
        ("work_mem", "-1"),
        ("extra_float_digits", "4"),
        ("enable_seqscan", "of"),
        ("enable_seqscan", "o"),
        ("datestyle", "sql, dmy"),
        ("search_path", "a, B, \"C\""),
        ("client_encoding", "win1252"),
    ] {
        let stock = match s.psql(&format!("set {name} = '{v}'; show {name}")) {
            Ok(v) => v.trim().lines().last().unwrap_or("").to_string(),
            Err(e) => e.lines().next().unwrap_or("").to_string(),
        };
        let mut t = g.clone();
        let v = t
            .flatten_set_args(name, &[guc::SetArg::Str(v.into())])
            .unwrap()
            .unwrap();
        let mine = match t.set(name, Some(&v), Context::Suset, Source::Session, Action::Set) {
            Ok(_) => t.show(name).unwrap().1,
            Err(e) => format!("ERROR:  {}", e.message.render()),
        };
        assert_eq!(mine, stock, "SET {name} = '{v}'");
    }
    g.take_messages();
}
