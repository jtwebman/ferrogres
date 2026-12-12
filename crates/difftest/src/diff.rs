//! Turns an [`Outcome`] into comparable lines and diffs two of them.

use crate::client::Outcome;
use parser::{Keyword, Lexer, LexerOptions, TokenKind as T};
use wire::{BackendMessage as B, TransactionStatus};

/// Classes of difference to ignore.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ignore {
    /// NoticeResponse (NOTICE, WARNING, ...).
    pub notices: bool,
    /// ParameterStatus changes.
    pub params: bool,
    /// Error/notice text: compare only severity and SQLSTATE.
    pub messages: bool,
    /// Row order: always compare rows as multisets.
    pub order: bool,
    /// Column type OIDs of user-defined types (>= 16384): stock's OID counter
    /// moves with timing (autovacuum, retries), so they differ between runs.
    pub user_oids: bool,
}

/// Whether row order is defined. Rows compare in order when the statement
/// has an `ORDER BY` outside parentheses, or doesn't start with SELECT,
/// WITH, VALUES, TABLE, INSERT, UPDATE, DELETE or MERGE (EXPLAIN, SHOW,
/// FETCH, COPY ... output order matters). Otherwise as multisets.
// ponytail: token heuristic. Misses e.g. `SELECT ... FROM (... ORDER BY) LIMIT`,
// and FETCH from an unordered cursor; a planner-aware check needs the parser.
pub fn ordered(sql: &str) -> bool {
    let mut lx = Lexer::new(sql, LexerOptions::default());
    let (mut depth, mut first, mut prev_order) = (0i32, true, false);
    while let Ok(t) = lx.next_token() {
        match t.kind {
            T::Eof => break,
            T::Char('(') => depth += 1,
            T::Char(')') => depth -= 1,
            T::Keyword(Keyword::BY) if prev_order && depth == 0 => return true,
            T::Keyword(k) if first => {
                use Keyword as K;
                let unordered = [
                    K::SELECT,
                    K::WITH,
                    K::VALUES,
                    K::TABLE,
                    K::INSERT,
                    K::UPDATE,
                    K::DELETE_P,
                    K::MERGE,
                ];
                if !unordered.contains(&k) {
                    return true;
                }
            }
            _ => {}
        }
        prev_order = t.kind == T::Keyword(Keyword::ORDER);
        first = false;
    }
    false
}

fn text(b: &[u8]) -> String {
    format!("{:?}", String::from_utf8_lossy(b))
}

/// Error/notice fields in a fixed order. Skips `S` (localized, `V` has the
/// same), `F`/`L`/`R` (source file, line and function differ by design) and `I`.
fn fields(kind: &str, f: &[(u8, Vec<u8>)], ig: &Ignore, out: &mut Vec<String>) {
    const NAMES: &[(u8, &str)] = &[
        (b'D', "detail"),
        (b'H', "hint"),
        (b'P', "position"),
        (b'p', "internal position"),
        (b'q', "internal query"),
        (b'W', "context"),
        (b's', "schema"),
        (b't', "table"),
        (b'c', "column"),
        (b'd', "datatype"),
        (b'n', "constraint"),
    ];
    // VERBOSE timings (`CPU: user: 0.00 s, ... elapsed: 0.01 s.`) differ run to run.
    let get = |c| {
        f.iter().find(|x| x.0 == c).map(|x| {
            let t = text(&x.1);
            if t.contains("CPU: user: ") {
                t.replace(|ch: char| ch.is_ascii_digit(), "#")
            } else {
                t
            }
        })
    };
    let raw = |c| {
        f.iter()
            .find(|x| x.0 == c)
            .map(|x| String::from_utf8_lossy(&x.1))
    };
    let sev = raw(b'V').or_else(|| raw(b'S')).unwrap_or_default();
    let code = raw(b'C').unwrap_or_default();
    if ig.messages {
        out.push(format!("{kind}: {sev} {code}"));
        return;
    }
    out.push(format!(
        "{kind}: {sev} {code} {}",
        get(b'M').unwrap_or_default()
    ));
    out.extend(
        NAMES
            .iter()
            .filter_map(|&(c, n)| Some(format!("  {n}: {}", get(c)?))),
    );
    // `I`: ferrogres' stable message id (DEVIATIONS.md), stock sends none.
    let known = |c: u8| b"SVCMFLRI".contains(&c) || NAMES.iter().any(|n| n.0 == c);
    out.extend(
        f.iter()
            .filter(|x| !known(x.0))
            .map(|x| format!("  field {:?}: {}", x.0 as char, text(&x.1))),
    );
}

/// One line per message (one per column for RowDescription), with ignored
/// classes dropped and, if `!ordered`, each run of rows sorted.
pub fn render(o: &Outcome, ordered: bool, ig: &Ignore) -> Vec<String> {
    let mut out = Vec::new();
    let mut run = 0; // start of the current run of rows
    let mut formats: Vec<i16> = vec![];
    for m in &o.msgs {
        let is_row = matches!(m, B::DataRow(_));
        if !is_row && !ordered {
            out[run..].sort();
        }
        match m {
            B::RowDescription(cols) => {
                formats = cols.iter().map(|c| c.format).collect();
                out.push(format!("columns: {}", cols.len()));
                for c in cols {
                    // Table OIDs differ between servers; everything else must match.
                    out.push(format!(
                        "  {} type {} typmod {} len {} attnum {} format {}",
                        text(&c.name),
                        if ig.user_oids && c.type_oid >= 16384 {
                            0
                        } else {
                            c.type_oid
                        },
                        c.type_modifier,
                        c.type_size,
                        c.column,
                        c.format
                    ));
                }
            }
            B::DataRow(vals) => {
                let v: Vec<String> = vals
                    .iter()
                    .enumerate()
                    .map(|(i, v)| match v.as_deref() {
                        None => "NULL".into(),
                        Some(b) if formats.get(i) == Some(&1) => b
                            .iter()
                            .fold(String::from("\\x"), |s, x| s + &format!("{x:02x}")),
                        Some(b) => text(b),
                    })
                    .collect();
                out.push(format!("row: {}", v.join(" | ")));
            }
            B::CommandComplete(tag) => out.push(format!("tag: {}", text(tag))),
            B::ErrorResponse(f) => fields("error", f, ig, &mut out),
            B::NoticeResponse(f) if !ig.notices => fields("notice", f, ig, &mut out),
            B::ParameterStatus { name, value } if !ig.params => {
                out.push(format!("parameter: {} = {}", text(name), text(value)))
            }
            B::NoticeResponse(_) | B::ParameterStatus { .. } => {}
            B::CopyData(d) => out.push(format!("copy data: {}", text(d))),
            B::CopyOutResponse(r) | B::CopyInResponse(r) => out.push(format!(
                "{}: format {} columns {:?}",
                if matches!(m, B::CopyInResponse(_)) {
                    "copy in"
                } else {
                    "copy out"
                },
                r.format,
                r.column_formats
            )),
            B::NotificationResponse {
                channel, payload, ..
            } => out.push(format!("notification: {} {}", text(channel), text(payload))),
            B::ReadyForQuery(s) => out.push(
                match s {
                    TransactionStatus::Idle => "ready: idle",
                    TransactionStatus::InBlock => "ready: in transaction",
                    TransactionStatus::Failed => "ready: failed transaction",
                }
                .into(),
            ),
            // Parse/Bind/CloseComplete, NoData, EmptyQueryResponse, CopyDone...
            m => out.push(format!("{m:?}")),
        }
        if !is_row {
            run = out.len();
        }
    }
    if !ordered {
        out[run..].sort();
    }
    if let Some(e) = &o.lost {
        out.push(format!("connection lost: {e}"));
    }
    out
}

/// A unified-style diff: the common prefix and suffix as up to 3 lines of
/// context, the differing middle as `-` (A) and `+` (B) lines.
// ponytail: not a real LCS diff; two scattered changes show as one block.
pub fn diff(a: &[String], b: &[String]) -> String {
    let pre = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..]
        .iter()
        .rev()
        .zip(b[pre..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let mut s = String::new();
    for l in &a[pre.saturating_sub(3)..pre] {
        s += &format!("  {l}\n");
    }
    for l in &a[pre..a.len() - suf] {
        s += &format!("- {l}\n");
    }
    for l in &b[pre..b.len() - suf] {
        s += &format!("+ {l}\n");
    }
    for l in a[a.len() - suf..].iter().take(3) {
        s += &format!("  {l}\n");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_heuristic() {
        assert!(ordered("select * from t order by 1"));
        assert!(ordered("select 1 union select 2 ORDER  BY 1;"));
        assert!(ordered("explain select * from t"));
        assert!(ordered("show datestyle"));
        assert!(!ordered("select * from t"));
        assert!(!ordered(
            "select string_agg(a order by a) over (order by b) from t"
        ));
        assert!(!ordered("with x as (select 1 order by 1) select * from x"));
        assert!(!ordered("insert into t values (1) returning *"));
        assert!(!ordered("select 'order by'"));
    }

    #[test]
    fn unordered_rows_sort_within_runs() {
        let row = |v: &str| B::DataRow(vec![Some(v.into())]);
        let o = Outcome {
            msgs: vec![row("b"), row("a"), B::CommandComplete(b"SELECT 2".to_vec())],
            lost: None,
        };
        let r = render(&o, false, &Ignore::default());
        assert_eq!(r, ["row: \"a\"", "row: \"b\"", "tag: \"SELECT 2\""]);
        let r = render(&o, true, &Ignore::default());
        assert_eq!(r[0], "row: \"b\"");
        let d = diff(&r, &render(&o, false, &Ignore::default()));
        assert_eq!(
            d,
            "- row: \"b\"\n- row: \"a\"\n+ row: \"a\"\n+ row: \"b\"\n  tag: \"SELECT 2\"\n"
        );
    }
}
