//! The WAL archiver (postmaster/pgarch.c, archive/shell_archive.c): copies
//! each completed segment marked `.ready` with `archive_command`, then
//! marks it `.done` so a checkpoint may remove or recycle it.

use crate::Shared;
use errors::{PgError, Severity, report, sqlstate};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};
use storage::{Smgr, xlogarchive};

/// pgarch.c `NUM_ARCHIVE_RETRIES`, `NUM_ORPHAN_CLEANUP_RETRIES`.
const NUM_ARCHIVE_RETRIES: u32 = 3;
const NUM_ORPHAN_CLEANUP_RETRIES: u32 = 3;
/// `PGARCH_AUTOWAKE_INTERVAL`: after giving up, try again this often.
const AUTOWAKE: Duration = Duration::from_secs(60);

/// `archive_mode` as `WalSettings` takes it.
pub fn mode(g: &guc::Guc) -> u8 {
    match g.enum_str("archive_mode") {
        "on" => xlogarchive::ARCHIVE_MODE_ON,
        "always" => xlogarchive::ARCHIVE_MODE_ALWAYS,
        _ => xlogarchive::ARCHIVE_MODE_OFF,
    }
}

/// `PgArchiverMain`: archive whatever is ready, then wait. Stock sleeps on
/// a latch set by each new `.ready` and by a reload; we look once a second,
/// and after giving up (`will try again later`) wait for a reload, a new
/// `.ready` or [`AUTOWAKE`].
pub fn archiver(shared: Arc<Shared>, data_dir: &Path) {
    let pid = shared.next_pid.fetch_add(1, Ordering::SeqCst);
    shared.stats.set_backend(pid, |b| b.aux = "archiver");
    let wait = shared.stats.wait_slot(pid);
    let smgr = Smgr::new(data_dir);
    // (when, reloads, ready files) of the last give-up
    let mut gave_up: Option<(Instant, u64, usize)> = None;
    loop {
        {
            let _w = wait.start(storage::wait_event::ARCHIVER_MAIN);
            thread::sleep(Duration::from_secs(1));
        }
        // (held during a checkpoint, which mustn't hold us up)
        if shared
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst)
            && *shared.checkpointing.lock().unwrap()
        {
            return; // shut down: the main thread ran the last pass
        }
        if let Some((at, reloads, n)) = gave_up {
            let ready = xlogarchive::ready_files(&smgr).len();
            if at.elapsed() < AUTOWAKE
                && reloads == shared.reloads.load(Ordering::SeqCst)
                && ready <= n
            {
                continue;
            }
        }
        let reloads = shared.reloads.load(Ordering::SeqCst);
        gave_up = (!copy_loop(&shared, &smgr)).then(|| {
            (
                Instant::now(),
                reloads,
                xlogarchive::ready_files(&smgr).len(),
            )
        });
    }
}

/// The shutdown's last pass (stock's archiver archives what is ready once
/// more when the postmaster tells it to exit), then `shell_archive_shutdown`.
pub fn last_pass(shared: &Shared, data_dir: &Path) {
    let log = |e: &PgError| shared.logger.log_as("archiver", e);

    copy_loop(shared, &Smgr::new(data_dir));
    if debug1(shared) {
        log(&report!(
            Debug1,
            sqlstate::SUCCESSFUL_COMPLETION,
            "archiver process shutting down"
        ));
    }
}

fn debug1(shared: &Shared) -> bool {
    shared.guc().str("log_min_messages").starts_with("debug")
}

fn warning(shared: &Shared, m: &'static str, path: String) {
    shared.logger.log_as(
        "archiver",
        &PgError::new(
            Severity::Warning,
            sqlstate::SUCCESSFUL_COMPLETION,
            m,
            errors::args![path],
        ),
    );
}

/// `pgarch_ArchiverCopyLoop`: archive the ready files, oldest first.
/// `false`: gave up for now (a command failed too often, or archiving
/// isn't configured).
fn copy_loop(shared: &Shared, smgr: &Smgr) -> bool {
    let log = |e: &PgError| shared.logger.log_as("archiver", e);

    let _one = shared.archiving.lock().unwrap_or_else(|e| e.into_inner());
    for xlog in xlogarchive::ready_files(smgr) {
        let (mut failures, mut orphan_failures) = (0, 0);
        loop {
            // a reload may have changed archive_command
            let g = shared.guc();
            let (cmd, lib) = (g.str("archive_command"), g.str("archive_library"));
            if !cmd.is_empty() && !lib.is_empty() {
                log(&report!(
                    Error,
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "both \"archive_command\" and \"archive_library\" set"
                )
                .detail(
                    "Only one of \"archive_command\", \"archive_library\" may be set.",
                    vec![],
                ));
                return false;
            }
            // archive_library: load it (`_PG_init`, `_PG_archive_module_init`)
            let mut module = None;
            if !lib.is_empty() {
                let mut mg = (*g).clone();
                match query::modules::archive_module(&shared.libraries, &mut mg, lib) {
                    Some(m) => module = Some((m, mg)),
                    None => {
                        log(&report!(
                            Error,
                            sqlstate::UNDEFINED_FILE,
                            "could not access file \"%s\": %m",
                            lib.to_string(),
                            "No such file or directory"
                        ));
                        return false;
                    }
                }
            }
            if let Some((m, mg)) = &module
                && let Err(d) = m.check_configured(&|n| mg.get(n))
            {
                log(&report!(
                    Warning,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "\"archive_mode\" enabled, yet archiving is not configured"
                )
                .detail("%s", errors::args![d]));
                return false;
            }
            if module.is_none() && cmd.is_empty() {
                log(&report!(
                    Warning,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "\"archive_mode\" enabled, yet archiving is not configured"
                )
                .detail("\"%s\" is not set.", errors::args!["archive_command"]));
                return false;
            }
            if !xlogarchive::segment_exists(smgr, &xlog) {
                let ready = format!("pg_wal/archive_status/{xlog}.ready");
                if xlogarchive::remove_ready(smgr, &xlog).is_ok() {
                    warning(shared, "removed orphan archive status file \"%s\"", ready);
                    break;
                }
                orphan_failures += 1;
                if orphan_failures >= NUM_ORPHAN_CLEANUP_RETRIES {
                    warning(
                        shared,
                        "removal of orphan archive status file \"%s\" failed too many times, will try again later",
                        ready,
                    );
                    return false;
                }
                thread::sleep(Duration::from_secs(1));
                continue;
            }
            if archive_one(shared, smgr, cmd, module.as_ref(), &xlog) {
                if let Err(e) = xlogarchive::mark_done(smgr, &xlog) {
                    let (code, m) = storage::smgr::file_error(&e);
                    let dir = "pg_wal/archive_status";
                    log(&PgError::new(
                        Severity::Warning,
                        code,
                        "could not rename file \"%s\" to \"%s\": %m",
                        errors::args![
                            format!("{dir}/{xlog}.ready"),
                            format!("{dir}/{xlog}.done"),
                            m
                        ],
                    ));
                }
                shared.stats.report_archiver(&xlog, false);
                break;
            }
            shared.stats.report_archiver(&xlog, true);
            failures += 1;
            if failures >= NUM_ARCHIVE_RETRIES {
                log(&report!(
                    Warning,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "archiving write-ahead log file \"%s\" failed too many times, will try again later",
                    xlog.clone()
                ));
                return false;
            }
            thread::sleep(Duration::from_secs(1));
        }
    }
    true
}

/// One file through the archive module, or `archive_command`.
fn archive_one(
    shared: &Shared,
    smgr: &Smgr,
    cmd: &str,
    module: Option<&(&'static dyn ext::hooks::ArchiveModule, guc::Guc)>,
    xlog: &str,
) -> bool {
    let Some((m, mg)) = module else {
        return archive_file(shared, smgr, cmd, xlog);
    };
    let path = format!("pg_wal/{xlog}");
    match ext::host::host_result(m.archive_file(&|n| mg.get(n), smgr.root(), xlog, &path)) {
        Ok(()) => true,
        Err(e) => {
            shared.logger.log_as("archiver", &e);
            false
        }
    }
}

/// shell_archive.c `shell_archive_file`: run `archive_command` with %p
/// (path from the data folder), %f (file name) and %% replaced.
fn archive_file(shared: &Shared, smgr: &Smgr, cmd: &str, xlog: &str) -> bool {
    let log = |e: &PgError| shared.logger.log_as("archiver", e);

    let cmd = match replace_placeholders(cmd, "archive_command", xlog, &format!("pg_wal/{xlog}")) {
        Ok(c) => c,
        Err(e) => {
            log(&e);
            return false;
        }
    };
    let status = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(&cmd)
        .current_dir(smgr.root())
        .status();
    let detail = |e: PgError| {
        e.detail(
            "The failed archive command was: %s",
            errors::args![cmd.clone()],
        )
    };
    let e = match status {
        Ok(s) if s.success() => {
            if debug1(shared) {
                log(&report!(
                    Debug1,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "archived write-ahead log file \"%s\"",
                    xlog.to_string()
                ));
            }
            return true;
        }
        // wait_result_is_any_signal(rc, true): the shell's "command not
        // found" codes count as a signal, which stock makes FATAL (the
        // archiver restarts)
        Ok(s) => match (s.code(), s.signal()) {
            (Some(code), _) => PgError::new(
                if code > 125 {
                    Severity::Fatal
                } else {
                    Severity::Log
                },
                sqlstate::SUCCESSFUL_COMPLETION,
                "archive command failed with exit code %d",
                errors::args![code],
            ),
            (None, Some(sig)) => PgError::new(
                Severity::Fatal,
                sqlstate::SUCCESSFUL_COMPLETION,
                "archive command was terminated by signal %d: %s",
                errors::args![sig, signal_name(sig)],
            ),
            (None, None) => report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "archive command exited with unrecognized status %d",
                s.into_raw()
            ),
        },
        Err(e) => {
            let (code, m) = storage::smgr::file_error(&e);
            PgError::new(
                Severity::Log,
                code,
                "could not execute command \"%s\": %m",
                errors::args![cmd.clone(), m],
            )
        }
    };
    log(&detail(e));
    false
}

/// `pg_strsignal` for the signals a command usually dies of.
fn signal_name(sig: i32) -> &'static str {
    match sig {
        1 => "Hangup",
        2 => "Interrupt",
        3 => "Quit",
        6 => "Abort trap",
        9 => "Killed",
        11 => "Segmentation fault",
        13 => "Broken pipe",
        15 => "Terminated",
        _ => "Unknown signal",
    }
}

/// common/wait_error.c `wait_result_to_str`.
pub(crate) fn wait_result_to_str(st: std::process::ExitStatus) -> String {
    match (st.code(), st.signal()) {
        (Some(127), _) => "command not found".into(),
        (Some(126), _) => "command not executable".into(),
        (Some(c), _) => format!("child process exited with exit code {c}"),
        (None, Some(s)) => format!(
            "child process was terminated by signal {s}: {}",
            signal_name(s)
        ),
        _ => "child process exited with unrecognized status".into(),
    }
}

/// xlogarchive.c `ExecuteRecoveryCommand`: `command` (the parameter
/// `name`) through the shell in the data folder, `%r` the segment of the
/// last restartpoint's redo point. A failure is a WARNING, or FATAL when
/// `fail_on_signal` and the command died of a signal (or wasn't found).
pub(crate) fn recovery_command(
    c: &storage::Cluster,
    command: &str,
    name: &str,
    fail_on_signal: bool,
) -> Result<(), PgError> {
    let control = storage::control::ControlFile::read(&c.smgr)?;
    let seg = c.seg_size();
    let r = storage::xlog::seg_file_name(control.timeline, control.redo / seg, seg);
    let cmd = replace_percent(command, name, &[('r', &r)])?;
    let st = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(&cmd)
        .current_dir(c.smgr.root())
        .status();
    let st = match st {
        Ok(st) if st.success() => return Ok(()),
        Ok(st) => st,
        Err(_) => return Ok(()),
    };
    let signal = st.signal().is_some() || st.code().is_some_and(|c| c > 125);
    let mut e = report!(
        Warning,
        sqlstate::SUCCESSFUL_COMPLETION,
        "%s \"%s\": %s",
        name.to_string(),
        command.to_string(),
        wait_result_to_str(st)
    );
    if fail_on_signal && signal {
        e.severity = Severity::Fatal;
        return Err(e);
    }
    Err(e)
}

/// common/percentrepl.c `replace_percent_placeholders` with letters "fp".
pub(crate) fn replace_placeholders(
    s: &str,
    param: &str,
    f: &str,
    p: &str,
) -> Result<String, PgError> {
    replace_percent(s, param, &[('f', f), ('p', p)])
}

/// common/percentrepl.c `replace_percent_placeholders`: `%x` for each
/// `(x, value)` of `with`, `%%` for `%`.
fn replace_percent(s: &str, param: &str, with: &[(char, &str)]) -> Result<String, PgError> {
    let bad = |d: &'static str, a: Vec<errors::Arg>| {
        report!(
            Error,
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid value for parameter \"%s\": \"%s\"",
            param.to_string(),
            s.to_string()
        )
        .detail(d, a)
    };
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let next = it.next();
        if let Some(v) = with.iter().find(|w| Some(w.0) == next) {
            out.push_str(v.1);
            continue;
        }
        match next {
            Some('%') => out.push('%'),
            None => {
                return Err(bad(
                    "String ends unexpectedly after escape character \"%%\".",
                    vec![],
                ));
            }
            Some(x) => {
                return Err(bad(
                    "String contains unexpected placeholder \"%%%c\".",
                    errors::args![x.to_string()],
                ));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders() {
        let r = |s| replace_placeholders(s, "archive_command", "F", "pg_wal/F");
        assert_eq!(r("cp %p /a/%f 100%%").unwrap(), "cp pg_wal/F /a/F 100%");
        assert!(r("cp %x").is_err());
        assert!(r("cp %").is_err());
    }
}
