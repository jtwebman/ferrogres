//! Single-user mode, `ferrogres --single [-D dir] [-E] [-j] [-F] [-O]
//! [-r file] [-c name=value] [dbname]`: a standalone backend reading
//! statements from stdin, what initdb runs after bootstrap
//! (postgres.c `PostgresSingleUserMain`, `InteractiveBackend`).
//!
//! It is our server without listeners: one session, connected over a
//! socket pair to a client in this process that reads the statements,
//! sends each as a simple query and prints the rows like stock's debug
//! printtup. No client authentication; the bootstrap superuser.
// matches src/backend/tcop/postgres.c PostgresSingleUserMain, InteractiveBackend
// matches src/backend/access/common/printtup.c debugtup

use crate::{LockFile, Shared};
use errors::{Result, error, sqlstate};
use std::io::{BufRead, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// The single-user switches; the rest go to the server's own parsing.
#[derive(Clone, Debug, Default)]
pub struct Opts {
    pub server_args: Vec<String>,
    /// `-j`: a statement ends at a semicolon followed by an empty line.
    semi_newline: bool,
    /// `-E`: echo each statement.
    echo: bool,
    /// `-r file`: output goes there.
    output: Option<String>,
    dbname: Option<String>,
}

impl Opts {
    pub fn parse(args: &[String]) -> Opts {
        let mut o = Opts::default();
        let mut it = args.iter().peekable();
        while let Some(a) = it.next() {
            match a.as_str() {
                "-j" => o.semi_newline = true,
                "-E" => o.echo = true,
                // -F (fsync off), -s/-t stats, -d debug level: not ours
                "-F" | "-s" => {}
                // -O: allow_system_table_mods
                "-O" => o
                    .server_args
                    .extend(["-c".into(), "allow_system_table_mods=on".into()]),
                "-r" => o.output = it.next().cloned(),
                "-d" => {
                    it.next();
                }
                a if a.starts_with("-r") => o.output = Some(a[2..].into()),
                a if a.starts_with("-d") => {}
                // -D dir, -c name=value, -p ...: an option and its value
                a if a.starts_with('-') && a.len() == 2 => {
                    o.server_args.push(a.into());
                    if let Some(v) = it.next() {
                        o.server_args.push(v.clone());
                    }
                }
                a if a.starts_with('-') => o.server_args.push(a.into()),
                // the database (the last non-option argument)
                a => o.dbname = Some(a.into()),
            }
        }
        o
    }
}

/// pg_hba for the standalone backend's own session: no authentication.
pub fn trust() -> Vec<query::hba::HbaLine> {
    let (mut toks, mut msgs) = (Vec::new(), Vec::new());
    query::hba::tokenize(
        "single-user",
        b"local all all trust\n",
        &mut toks,
        0,
        &mut msgs,
    );
    (toks.iter_mut())
        .filter_map(|t| query::hba::parse_hba_line(t, false, "", &mut msgs))
        .collect()
}

/// Run the standalone backend until stdin ends (or an error with
/// `exit_on_error`), then the shutdown checkpoint.
pub fn run(shared: Arc<Shared>, lock: LockFile, o: Opts) -> Result<()> {
    let io_err = |e: std::io::Error| {
        error!(
            sqlstate::IO_ERROR,
            "could not create socket pair: %s",
            e.to_string()
        )
    };
    let (server, client) = UnixStream::pair().map_err(io_err)?;
    let (w, sock, k) = (
        server.try_clone().map_err(io_err)?,
        server.try_clone().map_err(io_err)?,
        server.try_clone().map_err(io_err)?,
    );
    {
        let shared = shared.clone();
        crate::spawn_session(move || {
            let wake = Box::new(move || {
                let _ = w.shutdown(Shutdown::Read);
            });
            let kill = Box::new(move || {
                let _ = k.shutdown(Shutdown::Both);
            });
            crate::session::serve(server, None, None, Box::new(sock), wake, kill, shared)
        });
    }
    // InitPostgres in single-user mode: the bootstrap superuser
    let user = shared.catalogs().shared()?.role_name(10);
    let dbname = o.dbname.clone().unwrap_or_else(|| user.clone());
    let opts = vec![("user".into(), user), ("dbname".into(), dbname)];
    let mut out: Box<dyn Write> = match &o.output {
        Some(f) => Box::new(std::fs::File::create(f).map_err(|e| {
            error!(
                sqlstate::IO_ERROR,
                "could not open file \"%s\": %m",
                f.clone(),
                e.to_string()
            )
        })?),
        None => Box::new(std::io::stdout()),
    };
    let failed = match pgclient::Conn::connect_stream(opts, client) {
        // the session reported why (FATAL) in the server log
        Err(_) => true,
        Ok(mut conn) => {
            let _ = writeln!(out, "\nPostgreSQL stand-alone backend 19.0");
            let stdin = std::io::stdin();
            let mut input = stdin.lock();
            let mut failed = false;
            let exit_on_error = shared.guc().bool("exit_on_error");
            while let Some(q) = read_query(&mut input, o.semi_newline, &mut out) {
                if o.echo {
                    let _ = writeln!(out, "statement: {q}");
                }
                if !conn.send_query(&q) {
                    failed = true;
                    break;
                }
                while let Some(r) = conn.get_result() {
                    print_result(&mut out, &r);
                    if r.status == pgclient::Status::FatalError {
                        failed = true;
                    }
                }
                let _ = out.flush();
                // exit_on_error: the ERROR ends the backend (postgres.c
                // promotes it to FATAL); or the session is gone
                // ponytail: done here, not by the session (exit_on_error
                // isn't honoured over a connection)
                if failed && (exit_on_error || conn.transaction_status().is_none()) {
                    break;
                }
                failed = false;
            }
            let _ = writeln!(out);
            drop(conn);
            failed
        }
    };
    // the session ends (Terminate or FATAL), then ShutdownXLOG
    while shared
        .sessions
        .lock()
        .unwrap()
        .values()
        .any(|h| !h.autovacuum)
    {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    shared.shutting_down.store(true, Ordering::SeqCst);
    let mut stopped = shared.checkpointing.lock().unwrap();
    *stopped = true;
    let done = shared.cluster().shutdown();
    drop(stopped);
    drop(lock);
    done?;
    if failed {
        shared.logger.flush();
        std::process::exit(1);
    }
    Ok(())
}

/// `InteractiveBackend`: the next statement, `None` at the end of input.
/// Plain mode: a line, unless it ends with a backslash; `-j`: up to a
/// semicolon followed by an empty line.
fn read_query(input: &mut impl BufRead, semi_newline: bool, out: &mut dyn Write) -> Option<String> {
    let _ = write!(out, "backend> ");
    let _ = out.flush();
    let mut buf = String::new();
    loop {
        let mut line = String::new();
        match input.read_line(&mut line) {
            Ok(0) | Err(_) => {
                return (!buf.is_empty()).then_some(buf);
            }
            Ok(_) => {}
        }
        let nl = line.ends_with('\n');
        let text = line.trim_end_matches('\n');
        if semi_newline {
            // the newline that makes ";\n\n" ends it (and is dropped)
            if nl && text.is_empty() && buf.ends_with(";\n") {
                return Some(buf);
            }
            buf.push_str(&line);
        } else if let Some(t) = text.strip_suffix('\\').filter(|_| nl) {
            buf.push_str(t);
        } else {
            buf.push_str(text);
            buf.push('\n');
            return Some(buf);
        }
    }
}

/// printtup.c `debugStartup` / `debugtup`: each column's name and type,
/// then each row's values.
fn print_result(out: &mut dyn Write, r: &pgclient::PgResult) {
    if r.fields.is_empty() {
        return;
    }
    let ty = |f: &wire::FieldDescription| {
        let byval = f.type_size > 0 && f.type_size <= 8;
        format!(
            "(typeid = {}, len = {}, typmod = {}, byval = {})",
            f.type_oid,
            f.type_size,
            f.type_modifier,
            if byval { "t" } else { "f" }
        )
    };
    for (i, f) in r.fields.iter().enumerate() {
        let name = String::from_utf8_lossy(&f.name);
        let _ = writeln!(out, "\t{:2}: {name}\t{}", i + 1, ty(f));
    }
    let _ = writeln!(out, "\t----");
    for row in &r.rows {
        for (i, (f, v)) in r.fields.iter().zip(row).enumerate() {
            let Some(v) = v else { continue };
            let name = String::from_utf8_lossy(&f.name);
            let v = String::from_utf8_lossy(v);
            let _ = writeln!(out, "\t{:2}: {name} = \"{v}\"\t{}", i + 1, ty(f));
        }
        let _ = writeln!(out, "\t----");
    }
}
