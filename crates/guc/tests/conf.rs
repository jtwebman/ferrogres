//! postgresql.conf parsing and loading (guc-file.l, conffiles.c,
//! SelectConfigFiles).

use guc::{Context, Guc, Source, parse_config_file};
use std::fs;
use std::path::PathBuf;

fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("guc-conf-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn msgs(m: &[errors::PgError]) -> Vec<String> {
    m.iter().map(|e| e.message.render()).collect()
}

#[test]
fn includes_and_quoting() {
    let d = tmpdir("inc");
    let p = d.to_str().unwrap();
    fs::write(
        d.join("postgresql.conf"),
        "# comment\n\
         work_mem = 8MB   # trailing\n\
         search_path '\"$user\", public, ''x'''\n\
         include 'sub/a.conf'\n\
         include_if_exists 'missing.conf'\n\
         include_dir 'conf.d'\n\
         my.custom = on\n\
         log_line_prefix = '%m [%p] \\t'\n\
         work_mem = 16MB",
    )
    .unwrap();
    fs::create_dir_all(d.join("sub")).unwrap();
    fs::write(d.join("sub/a.conf"), "shared_buffers=1GB\n").unwrap();
    fs::create_dir_all(d.join("conf.d")).unwrap();
    fs::write(d.join("conf.d/02.conf"), "port = 6000\n").unwrap();
    fs::write(
        d.join("conf.d/01.conf"),
        "port = 5999\nmax_connections 42\n",
    )
    .unwrap();
    fs::write(d.join("conf.d/.hidden.conf"), "port = 1\n").unwrap();
    fs::write(d.join("conf.d/x.txt"), "port = 2\n").unwrap();

    let (items, m, ok) = parse_config_file(&format!("{p}/postgresql.conf"), true, None);
    assert!(ok, "{:?}", msgs(&m));
    assert_eq!(
        msgs(&m),
        [format!(
            "skipping missing configuration file \"{p}/missing.conf\""
        )]
    );
    let got: Vec<(String, String, u32)> = items
        .iter()
        .map(|i| (i.name.clone(), i.value.clone(), i.line))
        .collect();
    let want = [
        ("work_mem", "8MB", 2),
        ("search_path", "\"$user\", public, 'x'", 3),
        ("shared_buffers", "1GB", 1),
        ("port", "5999", 1),
        ("max_connections", "42", 2),
        ("port", "6000", 1),
        ("my.custom", "on", 7),
        ("log_line_prefix", "%m [%p] \t", 8),
        ("work_mem", "16MB", 9),
    ];
    let want: Vec<(String, String, u32)> = want
        .iter()
        .map(|(a, b, c)| (a.to_string(), b.to_string(), *c))
        .collect();
    assert_eq!(got, want);
    assert_eq!(items[2].file, format!("{p}/sub/a.conf"));

    // Loading applies the last duplicate, records file:line, and keeps
    // postgresql.auto.conf last.
    fs::write(d.join("postgresql.auto.conf"), "max_connections = 7\n").unwrap();
    let mut g = Guc::new();
    g.select_config_files(&d, "postgres").unwrap();
    assert!(
        g.take_messages()
            .iter()
            .all(|e| e.severity == errors::Severity::Log)
    );
    assert_eq!(g.show("work_mem").unwrap().1, "16MB");
    assert_eq!(
        g.sourcefile("work_mem"),
        Some((format!("{p}/postgresql.conf").as_str(), 9))
    );
    assert_eq!(g.show("port").unwrap().1, "6000");
    assert_eq!(g.show("max_connections").unwrap().1, "7");
    assert_eq!(g.show("shared_buffers").unwrap().1, "1GB");
    assert_eq!(g.show("my.custom").unwrap().1, "on");
    assert_eq!(g.source("work_mem"), Some(Source::File));
    assert_eq!(g.show("data_directory").unwrap().1, p);
    assert_eq!(g.show("hba_file").unwrap().1, format!("{p}/pg_hba.conf"));
    assert_eq!(
        g.show("config_file").unwrap().1,
        format!("{p}/postgresql.conf")
    );
    assert_eq!(g.show("timezone_abbreviations").unwrap().1, "Default");
}

#[test]
fn command_line_beats_file() {
    let d = tmpdir("argv");
    fs::write(d.join("postgresql.conf"), "port = 6000\n").unwrap();
    let mut g = Guc::new();
    g.set(
        "port",
        Some("7000"),
        Context::Postmaster,
        Source::Argv,
        guc::Action::Set,
    )
    .unwrap();
    g.select_config_files(&d, "postgres").unwrap();
    assert_eq!(g.show("port").unwrap().1, "7000");
}

#[test]
fn syntax_errors() {
    let d = tmpdir("syn");
    let f = d.join("postgresql.conf");
    let p = f.to_str().unwrap();
    fs::write(&f, "a = 1\nb = \nc = 'x' y\n= 3\nd = 'unterminated\ne 5").unwrap();
    let (items, m, ok) = parse_config_file(p, true, None);
    assert!(!ok);
    assert_eq!(
        msgs(&m),
        [
            format!("syntax error in file \"{p}\" line 2, near end of line"),
            format!("syntax error in file \"{p}\" line 3, near token \"y\""),
            format!("syntax error in file \"{p}\" line 4, near token \"=\""),
            format!("syntax error in file \"{p}\" line 5, near token \"'\""),
        ]
    );
    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["a", "e"]);

    // At startup, any error is fatal.
    let mut g = Guc::new();
    let e = g.select_config_files(&d, "postgres").unwrap_err();
    assert_eq!(
        e.message.render(),
        format!("configuration file \"{p}\" contains errors")
    );
    assert_eq!(e.code, errors::sqlstate::CONFIG_FILE_ERROR);
}

#[test]
fn bad_names_and_values() {
    let d = tmpdir("bad");
    let f = d.join("postgresql.conf");
    let p = f.to_str().unwrap();
    fs::write(d.join("postgresql.auto.conf"), "").unwrap();
    fs::write(&f, "no_such_thing = 1\n").unwrap();
    let mut g = Guc::new();
    assert!(g.select_config_files(&d, "postgres").is_err());
    assert_eq!(
        msgs(&g.take_messages()),
        [format!(
            "unrecognized configuration parameter \"no_such_thing\" in file \"{p}\" line 1"
        )]
    );

    fs::write(&f, "work_mem = lots\nshared_buffers = 1MB\n").unwrap();
    let mut g = Guc::new();
    assert!(g.select_config_files(&d, "postgres").is_err());
    assert_eq!(
        msgs(&g.take_messages()),
        ["invalid value for parameter \"work_mem\": \"lots\""]
    );

    // On reload, errors are logged and the rest applies.
    fs::write(&f, "work_mem = 2MB\n").unwrap();
    let mut g = Guc::new();
    g.select_config_files(&d, "postgres").unwrap();
    fs::write(&f, "work_mem = lots\nport = 1234\nenable_seqscan = off\n").unwrap();
    g.process_config_file(Context::Sighup).unwrap();
    assert_eq!(
        msgs(&g.take_messages()),
        [
            "invalid value for parameter \"work_mem\": \"lots\"".to_string(),
            "parameter \"port\" cannot be changed without restarting the server".into(),
            "parameter \"enable_seqscan\" changed to \"off\"".into(),
            format!("configuration file \"{p}\" contains errors; unaffected changes were applied"),
        ]
    );
    assert_eq!(g.show("enable_seqscan").unwrap().1, "off");
    assert_eq!(g.show("work_mem").unwrap().1, "2MB");
    // Removing a line resets it to the default.
    fs::write(&f, "").unwrap();
    g.process_config_file(Context::Sighup).unwrap();
    assert_eq!(g.show("enable_seqscan").unwrap().1, "on");
    assert_eq!(g.show("work_mem").unwrap().1, "4MB");
    assert!(msgs(&g.take_messages()).contains(
        &"parameter \"work_mem\" removed from configuration file, reset to default".into()
    ));
}

#[test]
fn missing_files() {
    let d = tmpdir("missing");
    let mut g = Guc::new();
    let e = g.select_config_files(&d, "postgres").unwrap_err();
    assert_eq!(
        e.message.render(),
        format!(
            "postgres: could not access the server configuration file \"{}/postgresql.conf\": No such file or directory",
            d.to_str().unwrap()
        )
    );
    fs::write(d.join("postgresql.conf"), "include 'nope.conf'\n").unwrap();
    let (_, m, ok) = parse_config_file(d.join("postgresql.conf").to_str().unwrap(), true, None);
    assert!(!ok);
    assert_eq!(
        msgs(&m),
        [format!(
            "could not open configuration file \"{}/nope.conf\": No such file or directory",
            d.to_str().unwrap()
        )]
    );
    fs::write(d.join("postgresql.conf"), "include 'postgresql.conf'\n").unwrap();
    let (_, m, _) = parse_config_file(d.join("postgresql.conf").to_str().unwrap(), true, None);
    assert_eq!(
        msgs(&m),
        [format!(
            "configuration file recursion in \"{}/postgresql.conf\"",
            d.to_str().unwrap()
        )]
    );
}
