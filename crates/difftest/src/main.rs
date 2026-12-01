//! `difftest`: run SQL against two servers and report the differences.

use difftest::client::Config;
use difftest::{Options, Session, Summary, compare, split};
use std::io::{Read, Write};
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "usage: difftest --a TARGET --b TARGET [options] [FILE...]

Runs each FILE (or stdin, also as '-') statement by statement on server A
(reference) and server B, each file in a fresh session on each, and prints
a diff for every statement whose replies differ. Exit code 1 if any differ.

  TARGET                 /socket/dir[:port] or host[:port] (port 5432)
  -U, --user NAME        user name (default $PGUSER, then $USER)
  -d, --dbname NAME      database (default $PGDATABASE, then the user name)
  --set NAME=VALUE       startup parameter for both sessions (repeatable),
                         e.g. --set 'DateStyle=Postgres, MDY'
  --binary               extended protocol with binary result formats (rows shown as hex)
  --extended             extended protocol (Parse/Bind/Describe/Execute/Sync)
  --timeout SECS         per-statement read timeout (default 60, 0 = none)
  --ignore-notices       ignore NOTICE/WARNING/... messages
  --ignore-params        ignore ParameterStatus changes
  --ignore-messages      compare only severity and SQLSTATE of errors/notices
  --ignore-order         always compare rows as multisets
";

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("difftest: {e}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<bool, String> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let (mut a, mut b, mut files) = (None, None, Vec::new());
    let mut user = env("PGUSER").or_else(|| env("USER")).unwrap_or_default();
    let mut dbname = env("PGDATABASE");
    let mut params = vec![("application_name".to_string(), "difftest".to_string())];
    let mut timeout = Some(Duration::from_secs(60));
    let mut opts = Options::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut val = || args.next().ok_or(format!("{arg} needs a value\n{USAGE}"));
        match arg.as_str() {
            "--a" | "-a" => a = Some(val()?),
            "--b" | "-b" => b = Some(val()?),
            "-U" | "--user" => user = val()?,
            "-d" | "--dbname" => dbname = Some(val()?),
            "--set" => {
                let v = val()?;
                let (k, v) = v
                    .split_once('=')
                    .ok_or(format!("--set {v}: need NAME=VALUE"))?;
                params.push((k.to_string(), v.to_string()));
            }
            "--timeout" => {
                let s: u64 = val()?.parse().map_err(|e| format!("--timeout: {e}"))?;
                timeout = (s > 0).then(|| Duration::from_secs(s));
            }
            "--extended" => opts.extended = true,
            "--binary" => opts.binary = true,
            "--ignore-notices" => opts.ignore.notices = true,
            "--ignore-params" => opts.ignore.params = true,
            "--ignore-messages" => opts.ignore.messages = true,
            "--ignore-order" => opts.ignore.order = true,
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(true);
            }
            s if s.starts_with('-') && s != "-" => {
                return Err(format!("unknown option {s}\n{USAGE}"));
            }
            _ => files.push(arg),
        }
    }
    let (Some(a), Some(b)) = (a, b) else {
        return Err(format!("--a and --b are required\n{USAGE}"));
    };
    if files.is_empty() {
        files.push("-".into());
    }
    let cfg = |t: &str| {
        let (host, port) = Config::target(t);
        Config {
            host,
            port,
            dbname: dbname.clone().unwrap_or_else(|| user.clone()),
            user: user.clone(),
            params: params.clone(),
            timeout,
        }
    };
    let (ca, cb) = (cfg(&a), cfg(&b));
    let mut total = Summary::default();
    let mut skipped = 0;
    let mut out = std::io::stdout().lock();
    for f in &files {
        let bytes = if f == "-" {
            let mut b = Vec::new();
            std::io::stdin().read_to_end(&mut b).map(|_| b)
        } else {
            std::fs::read(f)
        }
        .map_err(|e| format!("{f}: {e}"))?;
        // ponytail: input must be UTF-8 (the lexer takes &str); other bytes
        // become U+FFFD on both sides.
        let text = String::from_utf8_lossy(&bytes);
        if std::str::from_utf8(&bytes).is_err() {
            eprintln!("difftest: {f}: not valid UTF-8, invalid bytes replaced");
        }
        let script = split::split(&text);
        skipped += script.skipped_lines;
        let mut sa = Session::connect(ca.clone()).map_err(|e| format!("A: {e}"))?;
        let mut sb = Session::connect(cb.clone()).map_err(|e| format!("B: {e}"))?;
        let s =
            compare(&mut sa, &mut sb, &script, f, &opts, &mut out).map_err(|e| e.to_string())?;
        total.statements += s.statements;
        total.differ += s.differ;
    }
    if skipped > 0 {
        writeln!(out, "{skipped} psql meta-command lines skipped").map_err(|e| e.to_string())?;
    }
    writeln!(
        out,
        "{} statements, {} differ",
        total.statements, total.differ
    )
    .map_err(|e| e.to_string())?;
    Ok(total.differ == 0)
}
