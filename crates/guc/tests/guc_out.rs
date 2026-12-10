//! Values and messages from upstream's src/test/regress/expected/guc.out
//! (and other expected files that SET/SHOW), driven through the API the way
//! the SQL layer will: SET/RESET/SHOW plus the transaction and savepoint
//! hooks of xact.c.

use errors::PgError;
use guc::{Action, Context, Guc, SetArg, SetResult, Source};

/// A superuser session started the way pg_regress starts one
/// (PGDATESTYLE=Postgres, MDY in the startup packet).
struct Sess {
    g: Guc,
    savepoints: Vec<u32>,
}

fn render(e: &PgError) -> String {
    let mut s = format!("{}:  {}", e.severity.name(), e.message.render());
    if let Some(d) = &e.detail {
        s += &format!("\nDETAIL:  {}", d.render());
    }
    if let Some(h) = &e.hint {
        s += &format!("\nHINT:  {}", h.render());
    }
    s
}

fn s(v: &str) -> SetArg {
    SetArg::Str(v.into())
}

impl Sess {
    fn new() -> Sess {
        let mut g = Guc::new();
        g.start_backend(
            "postgres",
            true,
            &[("datestyle".into(), "Postgres, MDY".into())],
            "UTF8",
        )
        .unwrap();
        g.begin_reporting();
        Sess {
            g,
            savepoints: Vec::new(),
        }
    }

    /// One statement; outside a block it runs in its own transaction.
    fn stmt<T>(&mut self, f: impl FnOnce(&mut Guc) -> T) -> T {
        let implicit = self.g.nest_level() == 0;
        if implicit {
            self.g.start_transaction();
        }
        let r = f(&mut self.g);
        if implicit {
            self.g.end_nest_level(true, 1);
        }
        r
    }

    fn set_args(&mut self, name: &str, args: &[SetArg], local: bool) -> Result<(), String> {
        self.stmt(|g| {
            let v = g.flatten_set_args(name, args)?;
            let action = if local { Action::Local } else { Action::Set };
            g.set(name, v.as_deref(), Context::Suset, Source::Session, action)
                .map(|_| ())
        })
        .map_err(|e: PgError| render(&e))
    }

    fn set(&mut self, name: &str, v: &str) -> Result<(), String> {
        self.set_args(name, &[s(v)], false)
    }

    fn set_local(&mut self, name: &str, v: &str) {
        self.set_args(name, &[s(v)], true).unwrap()
    }

    fn reset(&mut self, name: &str) {
        self.set_args(name, &[], false).unwrap()
    }

    fn show(&mut self, name: &str) -> Result<String, String> {
        self.g.show(name).map(|(_, v)| v).map_err(|e| render(&e))
    }

    fn begin(&mut self) {
        self.g.start_transaction();
    }
    fn commit(&mut self) {
        self.g.end_nest_level(true, 1);
        self.savepoints.clear();
    }
    fn rollback(&mut self) {
        self.g.end_nest_level(false, 1);
        self.savepoints.clear();
    }
    fn savepoint(&mut self) {
        let l = self.g.new_nest_level();
        self.savepoints.push(l);
    }
    /// ROLLBACK TO n-th savepoint (0-based): abort it, then start it again.
    fn rollback_to(&mut self, n: usize) {
        let l = self.savepoints[n];
        self.g.end_nest_level(false, l);
        self.savepoints.truncate(n);
        self.savepoint();
    }
    fn release(&mut self, n: usize) {
        let l = self.savepoints[n];
        self.g.end_nest_level(true, l);
        self.savepoints.truncate(n);
    }

    fn check(&mut self, delay: &str, datestyle: &str) {
        assert_eq!(self.show("vacuum_cost_delay").unwrap(), delay);
        assert_eq!(self.show("datestyle").unwrap(), datestyle);
    }
}

#[test]
fn guc_out_basics() {
    let mut t = Sess::new();
    assert_eq!(t.show("datestyle").unwrap(), "Postgres, MDY");
    assert_eq!(
        t.set("intervalstyle", "asd").unwrap_err(),
        "ERROR:  invalid value for parameter \"IntervalStyle\": \"asd\"\n\
         HINT:  Available values: postgres, postgres_verbose, sql_standard, iso_8601."
    );
    t.set_args("vacuum_cost_delay", &[SetArg::Int(40)], false)
        .unwrap();
    t.set("datestyle", "ISO, YMD").unwrap();
    t.check("40ms", "ISO, YMD");

    // List GUCs.
    t.set_args(
        "search_path",
        &[s("pg_catalog"), s("foo"), s("Bar"), s("")],
        false,
    )
    .unwrap();
    assert_eq!(
        t.show("search_path").unwrap(),
        "pg_catalog, foo, \"Bar\", \"\""
    );
    t.set_args("search_path", &[SetArg::Null], false).unwrap();
    assert_eq!(t.show("search_path").unwrap(), "");
    assert_eq!(
        t.set_args("enable_seqscan", &[SetArg::Null], false)
            .unwrap_err(),
        "ERROR:  NULL is an invalid value for enable_seqscan"
    );
    t.reset("search_path");
    assert_eq!(t.show("search_path").unwrap(), "\"$user\", public");
    // set_config('output_plugin_libraries', 'pgoutput,', true)
    assert_eq!(
        t.stmt(|g| g.set(
            "output_plugin_libraries",
            Some("pgoutput,"),
            Context::Suset,
            Source::Session,
            Action::Local
        ))
        .map_err(|e| render(&e))
        .unwrap_err(),
        "ERROR:  invalid value for parameter \"output_plugin_libraries\": \"pgoutput,\"\n\
         DETAIL:  List syntax is invalid."
    );

    // SET LOCAL has no effect outside of a transaction block.
    t.set_local("vacuum_cost_delay", "50");
    t.set_local("datestyle", "SQL");
    t.check("40ms", "ISO, YMD");

    // SET LOCAL within a transaction that commits.
    t.begin();
    t.set_local("vacuum_cost_delay", "50");
    t.set_local("datestyle", "SQL");
    t.check("50ms", "SQL, YMD");
    t.commit();
    t.check("40ms", "ISO, YMD");

    // SET should be reverted after ROLLBACK.
    t.begin();
    t.set("vacuum_cost_delay", "60").unwrap();
    t.set("datestyle", "German").unwrap();
    t.check("60ms", "German, DMY");
    t.rollback();
    t.check("40ms", "ISO, YMD");

    // Subtransactions.
    t.begin();
    t.set("vacuum_cost_delay", "70").unwrap();
    t.set("datestyle", "MDY").unwrap();
    assert_eq!(t.show("datestyle").unwrap(), "ISO, MDY");
    t.savepoint(); // first_sp
    t.set_args("vacuum_cost_delay", &[SetArg::Float("80.1".into())], false)
        .unwrap();
    assert_eq!(t.show("vacuum_cost_delay").unwrap(), "80100us");
    t.set("datestyle", "German, DMY").unwrap();
    assert_eq!(t.show("datestyle").unwrap(), "German, DMY");
    t.rollback_to(0);
    assert_eq!(t.show("datestyle").unwrap(), "ISO, MDY");
    t.savepoint(); // second_sp
    t.set("vacuum_cost_delay", "900us").unwrap();
    t.set("datestyle", "SQL, YMD").unwrap();
    assert_eq!(t.show("datestyle").unwrap(), "SQL, YMD");
    t.savepoint(); // third_sp
    t.set("vacuum_cost_delay", "100").unwrap();
    assert_eq!(t.show("vacuum_cost_delay").unwrap(), "100ms");
    t.set("datestyle", "Postgres, MDY").unwrap();
    assert_eq!(t.show("datestyle").unwrap(), "Postgres, MDY");
    t.rollback_to(2);
    t.check("900us", "SQL, YMD");
    t.rollback_to(1);
    t.check("70ms", "ISO, MDY");
    t.rollback();
    t.check("40ms", "ISO, YMD");

    // SET LOCAL with savepoints.
    t.begin();
    t.savepoint();
    t.set_local("vacuum_cost_delay", "30");
    t.set_local("datestyle", "Postgres, MDY");
    t.check("30ms", "Postgres, MDY");
    t.rollback_to(0);
    t.check("40ms", "ISO, YMD");
    t.rollback();
    t.check("40ms", "ISO, YMD");

    // SET LOCAL persists through RELEASE.
    t.begin();
    t.savepoint();
    t.set_local("vacuum_cost_delay", "30");
    t.set_local("datestyle", "Postgres, MDY");
    t.release(0);
    t.check("30ms", "Postgres, MDY");
    t.rollback();
    t.check("40ms", "ISO, YMD");

    // SET followed by SET LOCAL.
    t.begin();
    t.set("vacuum_cost_delay", "40").unwrap();
    t.set_local("vacuum_cost_delay", "50");
    assert_eq!(t.show("vacuum_cost_delay").unwrap(), "50ms");
    t.set("datestyle", "ISO, DMY").unwrap();
    t.set_local("datestyle", "Postgres, MDY");
    assert_eq!(t.show("datestyle").unwrap(), "Postgres, MDY");
    t.commit();
    t.check("40ms", "ISO, DMY");

    // RESET goes back to the value from the startup packet.
    t.set_args("datestyle", &[s("iso"), s("ymd")], false)
        .unwrap();
    assert_eq!(t.show("datestyle").unwrap(), "ISO, YMD");
    t.reset("datestyle");
    assert_eq!(t.show("datestyle").unwrap(), "Postgres, MDY");

    // Simple errors.
    assert_eq!(
        t.set("seq_page_cost", "NaN").unwrap_err(),
        "ERROR:  invalid value for parameter \"seq_page_cost\": \"NaN\""
    );
    assert_eq!(
        t.set("vacuum_cost_delay", "10s").unwrap_err(),
        "ERROR:  10000 ms is outside the valid range for parameter \"vacuum_cost_delay\" (0 ms .. 100 ms)"
    );
    assert_eq!(
        t.set_args("no_such_variable", &[SetArg::Int(42)], false)
            .unwrap_err(),
        "ERROR:  unrecognized configuration parameter \"no_such_variable\""
    );

    // DISCARD ALL does RESET ALL.
    t.set("vacuum_cost_delay", "13").unwrap();
    assert_eq!(t.show("vacuum_cost_delay").unwrap(), "13ms");
    t.stmt(|g| g.reset_all());
    assert_eq!(t.show("vacuum_cost_delay").unwrap(), "0");
}

#[test]
fn custom_gucs() {
    let mut t = Sess::new();
    assert_eq!(
        t.show("custom.my_guc").unwrap_err(),
        "ERROR:  unrecognized configuration parameter \"custom.my_guc\""
    );
    t.set_args("custom.my_guc", &[SetArg::Int(42)], false)
        .unwrap();
    assert_eq!(t.show("custom.my_guc").unwrap(), "42");
    t.reset("custom.my_guc");
    assert_eq!(t.show("custom.my_guc").unwrap(), "");
    t.set("custom.my.qualified.guc", "foo").unwrap();
    assert_eq!(t.show("custom.my.qualified.guc").unwrap(), "foo");
    assert_eq!(
        t.set_args("custom.bad-guc", &[SetArg::Int(42)], false)
            .unwrap_err(),
        "ERROR:  invalid configuration parameter name \"custom.bad-guc\"\n\
         DETAIL:  Custom parameter names must be two or more simple identifiers separated by dots."
    );
    assert_eq!(
        t.show("custom.bad-guc").unwrap_err(),
        "ERROR:  unrecognized configuration parameter \"custom.bad-guc\""
    );
    assert_eq!(
        t.set("special.weird name", "foo").unwrap_err(),
        "ERROR:  invalid configuration parameter name \"special.weird name\"\n\
         DETAIL:  Custom parameter names must be two or more simple identifiers separated by dots."
    );
    t.set("plpgsql.extra_foo_warnings", "true").unwrap();
    t.g.mark_prefix_reserved("plpgsql"); // LOAD 'plpgsql'
    let w: Vec<String> = t.g.take_messages().iter().map(render).collect();
    assert_eq!(
        w,
        [
            "WARNING:  invalid configuration parameter name \"plpgsql.extra_foo_warnings\", removing it\n\
          DETAIL:  \"plpgsql\" is now a reserved prefix."
        ]
    );
    assert_eq!(
        t.set("plpgsql.extra_foo_warnings", "true").unwrap_err(),
        "ERROR:  invalid configuration parameter name \"plpgsql.extra_foo_warnings\"\n\
         DETAIL:  \"plpgsql\" is a reserved prefix."
    );
    assert_eq!(
        t.show("plpgsql.extra_foo_warnings").unwrap_err(),
        "ERROR:  unrecognized configuration parameter \"plpgsql.extra_foo_warnings\""
    );
    // current_setting(name, true)
    assert_eq!(t.g.show_opt("nosuch.setting"), None);
    t.set("nosuch.setting", "nada").unwrap();
    assert_eq!(t.g.show_opt("nosuch.setting").as_deref(), Some("nada"));
    // Placeholders stay out of SHOW ALL.
    assert!(t.g.show_all(true).iter().all(|(n, ..)| !n.contains('.')));
}

#[test]
fn log_min_messages() {
    let mut t = Sess::new();
    let bad = |t: &mut Sess, v: &str| t.set("log_min_messages", v).unwrap_err();
    assert_eq!(
        bad(&mut t, "foo"),
        "ERROR:  invalid value for parameter \"log_min_messages\": \"foo\"\nDETAIL:  Unrecognized log level: \"foo\"."
    );
    t.set("log_min_messages", "fatal").unwrap();
    assert_eq!(t.show("log_min_messages").unwrap(), "fatal");
    let details = [
        (
            "checkpointer:debug2, autovacuum:debug1",
            "Default log level was not defined.",
        ),
        (
            "debug1, backend:error, fatal",
            "Redundant specification of default log level.",
        ),
        (
            "backend:error, debug1, backend:warning",
            "Redundant log level specification for process type \"backend\".",
        ),
        (
            "backend:error, foo:fatal, archiver:debug1",
            "Unrecognized process type \"foo\".",
        ),
        (
            "backend:error, checkpointer:bar, archiver:debug1",
            "Unrecognized log level for process type \"checkpointer\": \"bar\".",
        ),
    ];
    for (v, d) in details {
        assert_eq!(
            bad(&mut t, v),
            format!(
                "ERROR:  invalid value for parameter \"log_min_messages\": \"{v}\"\nDETAIL:  {d}"
            )
        );
    }
    t.set(
        "log_min_messages",
        "backend:error, checkpointer:debug3, fatal, archiver:debug2, autovacuum:debug1, walsender:debug3",
    )
    .unwrap();
    assert_eq!(
        t.show("log_min_messages").unwrap(),
        "fatal, archiver:debug2, autovacuum:debug1, backend:error, checkpointer:debug3, walsender:debug3"
    );
    t.set("log_min_messages", "autovacuum:debug1, warning")
        .unwrap();
    assert_eq!(
        t.show("log_min_messages").unwrap(),
        "warning, autovacuum:debug1"
    );
}

#[test]
fn misc_checks() {
    let mut t = Sess::new();
    t.set("default_with_oids", "f").unwrap();
    assert_eq!(
        t.set("default_with_oids", "t").unwrap_err(),
        "ERROR:  tables declared WITH OIDS are not supported"
    );
    // strings.out
    assert_eq!(
        t.set("standard_conforming_strings", "off").unwrap_err(),
        "ERROR:  non-standard string literals are not supported"
    );
    assert_eq!(
        t.set("enable_seqscan", "maybe").unwrap_err(),
        "ERROR:  parameter \"enable_seqscan\" requires a Boolean value"
    );
    assert_eq!(
        t.set("work_mem", "1 foo").unwrap_err(),
        "ERROR:  invalid value for parameter \"work_mem\": \"1 foo\"\n\
         HINT:  Valid units for this parameter are \"B\", \"kB\", \"MB\", \"GB\", and \"TB\"."
    );
    assert_eq!(
        t.set("work_mem", "1e10").unwrap_err(),
        "ERROR:  invalid value for parameter \"work_mem\": \"1e10\"\nHINT:  Value exceeds integer range."
    );
    assert_eq!(
        t.set("work_mem", "1").unwrap_err(),
        "ERROR:  1 kB is outside the valid range for parameter \"work_mem\" (64 kB .. 2147483647 kB)"
    );
    t.set("work_mem", "3MB").unwrap();
    assert_eq!(t.show("work_mem").unwrap(), "3MB");
    assert_eq!(t.g.get("work_mem").as_deref(), Some("3072"));
    assert_eq!(
        t.set("port", "5433").unwrap_err(),
        "ERROR:  parameter \"port\" cannot be changed without restarting the server"
    );
    assert_eq!(
        t.set("server_version", "1").unwrap_err(),
        "ERROR:  parameter \"server_version\" cannot be changed"
    );
    assert_eq!(
        t.set("max_wal_size", "1GB").unwrap_err(),
        "ERROR:  parameter \"max_wal_size\" cannot be changed now"
    );
    assert_eq!(
        t.set("log_connections", "on").unwrap_err(),
        "ERROR:  parameter \"log_connections\" cannot be set after connection start"
    );
    assert_eq!(
        t.set_args("work_mem", &[s("1MB"), s("2MB")], false)
            .unwrap_err(),
        "ERROR:  SET work_mem takes only one argument"
    );
    // A non-superuser can't set SUSET parameters.
    assert_eq!(
        t.stmt(|g| g.set(
            "log_min_messages",
            Some("debug1"),
            Context::Userset,
            Source::Session,
            Action::Set
        ))
        .map_err(|e| render(&e))
        .unwrap_err(),
        "ERROR:  permission denied to set parameter \"log_min_messages\""
    );
    // Old names map to new ones; SHOW uses the canonical spelling.
    t.set("sort_mem", "2MB").unwrap();
    assert_eq!(
        t.g.show("SORT_MEM").unwrap(),
        ("work_mem".into(), "2MB".into())
    );
    assert_eq!(t.g.show("datestyle").unwrap().0, "DateStyle");
    // Enum aliases show their canonical names.
    t.set("wal_compression", "on").unwrap();
    assert_eq!(t.show("wal_compression").unwrap(), "zstd");
    t.set("client_min_messages", "debug").unwrap();
    assert_eq!(t.show("client_min_messages").unwrap(), "debug2");
    t.set("client_encoding", "latin1").unwrap();
    assert_eq!(t.show("client_encoding").unwrap(), "LATIN1");
    t.set("application_name", "h\u{e9}").unwrap();
    assert_eq!(t.show("application_name").unwrap(), "h\\xc3\\xa9");
    t.set("datestyle", "euro").unwrap();
    assert_eq!(t.show("datestyle").unwrap(), "Postgres, DMY");
    assert_eq!(
        t.set("datestyle", "iso, sql").unwrap_err(),
        "ERROR:  invalid value for parameter \"DateStyle\": \"iso, sql\"\n\
         DETAIL:  Conflicting \"DateStyle\" specifications."
    );
    assert_eq!(
        t.set("datestyle", "foo").unwrap_err(),
        "ERROR:  invalid value for parameter \"DateStyle\": \"foo\"\nDETAIL:  Unrecognized key word: \"foo\"."
    );
    t.set("datestyle", "default, dmy").unwrap();
    assert_eq!(t.show("datestyle").unwrap(), "Postgres, DMY");
    // Name truncation for GUC_IS_NAME.
    let long = "x".repeat(70);
    t.set("application_name", &long).unwrap();
    assert_eq!(t.show("application_name").unwrap().len(), 63);
    let notices: Vec<String> = t.g.take_messages().iter().map(render).collect();
    assert_eq!(
        notices,
        [format!(
            "NOTICE:  identifier \"{long}\" will be truncated to \"{}\"",
            &long[..63]
        )]
    );
}

#[test]
fn reporting() {
    let mut t = Sess::new();
    assert!(t.g.take_reports().is_empty());
    t.set("datestyle", "SQL").unwrap();
    t.set("application_name", "x").unwrap();
    t.set("work_mem", "8MB").unwrap(); // not GUC_REPORT
    assert_eq!(
        t.g.take_reports(),
        [
            ("application_name".into(), "x".into()),
            ("DateStyle".into(), "SQL, MDY".into())
        ]
    );
    // Changed and changed back within one transaction: nothing to report.
    t.begin();
    t.set("application_name", "y").unwrap();
    t.rollback();
    assert!(t.g.take_reports().is_empty());
    // SET SESSION AUTHORIZATION resets role.
    t.set("role", "bob").unwrap();
    t.set("session_authorization", "alice").unwrap();
    assert_eq!(t.show("role").unwrap(), "none");
    assert_eq!(
        t.g.take_reports(),
        [("session_authorization".into(), "alice".into())]
    );
}

#[test]
fn set_from_file_does_not_override_session() {
    let mut g = Guc::new();
    g.set(
        "work_mem",
        Some("8MB"),
        Context::Userset,
        Source::Session,
        Action::Set,
    )
    .unwrap();
    let r = g
        .set(
            "work_mem",
            Some("16MB"),
            Context::Sighup,
            Source::File,
            Action::Set,
        )
        .unwrap();
    assert_eq!(r, SetResult::NotApplied); // but it becomes the reset value
    assert_eq!(g.show("work_mem").unwrap().1, "8MB");
    g.set(
        "work_mem",
        None,
        Context::Userset,
        Source::Session,
        Action::Set,
    )
    .unwrap();
    assert_eq!(g.show("work_mem").unwrap().1, "16MB");
    // Bad values from a file are LOG messages, not errors.
    let r = g
        .set(
            "work_mem",
            Some("x"),
            Context::Sighup,
            Source::File,
            Action::Set,
        )
        .unwrap();
    assert_eq!(r, SetResult::Failed);
    let m = g.take_messages();
    assert_eq!(
        render(&m[0]),
        "LOG:  invalid value for parameter \"work_mem\": \"x\""
    );
}
