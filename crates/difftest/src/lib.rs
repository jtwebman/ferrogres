//! Differential testing: send the same SQL to two servers (A, the stock
//! reference, and B, ferrogres), each in its own session, statement by
//! statement, and report every difference in what they send back.
//!
//! Compared per statement: RowDescription (names, type OIDs, typmods,
//! lengths, attnums, formats; not table OIDs), rows (text values, NULLs),
//! command tags, errors and notices (every field except the localized
//! severity `S` and the source location `F`/`L`/`R`), ParameterStatus
//! changes, COPY data, notifications and the final transaction status.
//! Row order: see [`diff::ordered`].
//!
//! The pieces are reusable: [`client::Client`] is a small blocking client,
//! [`split::split`] cuts a script into statements, [`diff::render`] turns a
//! reply into comparable lines.

pub mod client;
pub mod diff;
pub mod qgen;
pub mod split;

/// A stock-dependent test has nothing to compare against: print why and
/// return (the caller returns), or fail under `FERRO_STRICT=1` / `CI=1`
/// (scripts/check.sh sets it and starts the stock server).
pub fn skip(why: &str) {
    if std::env::var_os("FERRO_STRICT").is_some() || std::env::var_os("CI").is_some() {
        panic!("{why}, and FERRO_STRICT/CI is set");
    }
    eprintln!("skipping: {why}");
}

use client::{Client, Config, Outcome};
use diff::Ignore;
use split::Script;
use std::io::{self, Write};

/// One server's session. Reconnects on the next statement after the
/// connection is lost.
pub struct Session {
    pub config: Config,
    client: Option<Client>,
}

impl Session {
    pub fn connect(config: Config) -> Result<Session, String> {
        let client = Some(Client::connect(&config)?);
        Ok(Session { config, client })
    }

    /// The notices (`C: message`) the server sent while logging in.
    pub fn startup_notices(&self) -> Vec<String> {
        let get = |f: &[(u8, Vec<u8>)], k| {
            f.iter()
                .find(|x| x.0 == k)
                .map_or_else(String::new, |x| String::from_utf8_lossy(&x.1).into_owned())
        };
        let n = self.client.iter().flat_map(|c| &c.notices);
        n.map(|f| format!("{} {}: {}", get(f, b'S'), get(f, b'C'), get(f, b'M')))
            .collect()
    }

    pub fn run(
        &mut self,
        sql: &str,
        copy_data: Option<&[u8]>,
        extended: bool,
        binary: bool,
    ) -> Outcome {
        let mut c = match self.client.take() {
            Some(c) => c,
            None => match Client::connect(&self.config) {
                Ok(c) => c,
                Err(e) => {
                    return Outcome {
                        msgs: vec![],
                        lost: Some(format!("could not reconnect: {e}")),
                    };
                }
            },
        };
        let o = c.run(sql, copy_data, extended || binary, binary);
        if o.lost.is_none() {
            self.client = Some(c);
        }
        o
    }

    /// [`Client::run_msgs`] on the session's connection.
    pub fn run_msgs(&mut self, msgs: &[wire::FrontendMessage]) -> Outcome {
        match &mut self.client {
            Some(c) => c.run_msgs(msgs),
            None => Outcome {
                msgs: vec![],
                lost: Some("not connected".into()),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    pub ignore: Ignore,
    /// Use the extended protocol instead of simple Query messages.
    pub extended: bool,
    /// Request binary result formats (implies `extended`).
    pub binary: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub statements: usize,
    pub differ: usize,
}

/// Runs `script` on both sessions and writes a diff for each statement
/// whose replies differ. `name` labels the statements (`file:line`).
pub fn compare(
    a: &mut Session,
    b: &mut Session,
    script: &Script,
    name: &str,
    opts: &Options,
    out: &mut impl Write,
) -> io::Result<Summary> {
    let mut sum = Summary::default();
    for st in &script.statements {
        sum.statements += 1;
        let data = st.copy_data.as_deref();
        let ordered = !opts.ignore.order && diff::ordered(&st.sql);
        let ra = diff::render(
            &a.run(&st.sql, data, opts.extended, opts.binary),
            ordered,
            &opts.ignore,
        );
        let rb = diff::render(
            &b.run(&st.sql, data, opts.extended, opts.binary),
            ordered,
            &opts.ignore,
        );
        if ra == rb {
            continue;
        }
        sum.differ += 1;
        let how = if ordered { "" } else { " (rows unordered)" };
        writeln!(out, "=== {name}:{}{how}", st.line)?;
        // ponytail: long statements are cut at 20 lines.
        for l in st.sql.lines().take(20) {
            writeln!(out, "  | {l}")?;
        }
        writeln!(
            out,
            "--- A {}:{}\n+++ B {}:{}",
            a.config.host, a.config.port, b.config.host, b.config.port
        )?;
        write!(out, "{}", diff::diff(&ra, &rb))?;
    }
    Ok(sum)
}
