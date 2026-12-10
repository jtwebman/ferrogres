//! Dependency-free robustness fuzzing of the XML engine (no cargo-fuzz here):
//! a seeded xorshift PRNG mutates the corpus in corpus.txt (literals from
//! upstream xml.sql, xmlmap.sql and contrib/xml2/sql/xml2.sql). Properties:
//! no panic, no stack overflow (deep nesting is refused or handled), and no
//! case slower than BUDGET (entity expansion, quadratic blowups).
//!
//! Default: a few thousand cases per target. `XML_FUZZ_SECS=600` runs each
//! target for that long with fresh seeds; `XML_FUZZ_SEED=n` reruns one
//! case (the seed a failure prints). The case in flight is also written to
//! `$CARGO_TARGET_TMPDIR/xml-fuzz-last-<target>.txt`, for crashes that abort.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use xml::xpath::{self, Value, XNode, XPath};
use xml::xslt::Stylesheet;
use xml::{XmlOption, parse, serialize};

const BUDGET: Duration = Duration::from_secs(5);
const STACK: usize = 8 << 20;
const CASES: u64 = 1500;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

const TOKENS: &[&str] = &[
    "<",
    ">",
    "&",
    "]]>",
    "<![CDATA[",
    "<!--",
    "-->",
    "<?",
    "?>",
    "<!ENTITY",
    "<!DOCTYPE",
    "<!ELEMENT",
    "<!ATTLIST",
    "&#",
    "&#x",
    "&amp;",
    "&lt;",
    "&e;",
    "xmlns:",
    "xmlns=\"\"",
    "\"",
    "'",
    "/>",
    "</",
    "=",
    "\u{0}",
    "\u{fffe}",
    "\u{10ffff}",
    "é",
    "xsl:",
    "<xsl:",
    "select=\"",
    "match=\"",
    "//",
    "..",
    "::",
    "[",
    "]",
    "(",
    ")",
    "|",
    "$",
    "@",
    "*",
    "ancestor::",
    "count(",
    "id(",
    "last()",
    "-",
    "1e",
    ".",
    "<xsl:template match=\"*\">",
    "<xsl:apply-templates/>",
    "<xsl:call-template name=\"t\"/>",
    "<xsl:for-each select=\"//*\">",
    "<xsl:copy-of select=\".\"/>",
    "<xsl:variable name=\"v\">",
];

/// What deep nesting looks like for each target: repeated openers.
const OPENERS: &[&str] = &[
    "<a>",
    "<a b='",
    "<!--",
    "(",
    "((",
    "a/",
    "[",
    "not(",
    "-",
    "<xsl:if test=\"1\">",
    "<xsl:for-each select=\".\">",
    "<xsl:template match=\"/\"><xsl:apply-templates select=\".\"/>",
    "&e;",
    "<![CDATA[",
];

struct Corpus {
    xml: Vec<String>,
    xpath: Vec<String>,
    xslt: Vec<String>,
}

fn corpus() -> Corpus {
    let text =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/corpus.txt")).unwrap();
    let mut c = Corpus {
        xml: vec![],
        xpath: vec![],
        xslt: vec![],
    };
    for part in text.split("@@").skip(1) {
        let (kind, body) = part.split_once('\n').unwrap();
        let body = body.strip_suffix('\n').unwrap_or(body).to_string();
        match kind {
            "xml" => c.xml.push(body),
            "xpath" => c.xpath.push(body),
            _ => c.xslt.push(body),
        }
    }
    c
}

fn mutate(r: &mut Rng, base: &str, other: &str) -> String {
    let mut b = base.as_bytes().to_vec();
    for _ in 0..1 + r.below(4) {
        let at = r.below(b.len() + 1);
        match r.below(8) {
            0 if !b.is_empty() => {
                let bit = 1 << r.below(8);
                let i = at.min(b.len() - 1);
                b[i] ^= bit;
            }
            1 | 2 => {
                let t = TOKENS[r.below(TOKENS.len())];
                b.splice(at..at, t.bytes());
            }
            3 if !b.is_empty() => {
                let end = (at + 1 + r.below(8)).min(b.len());
                b.drain(at.min(end)..end);
            }
            4 => b.truncate(at),
            5 => {
                let o = other.as_bytes();
                let (s, e) = (r.below(o.len() + 1), r.below(o.len() + 1));
                b.splice(at..at, o[s.min(e)..s.max(e)].iter().copied());
            }
            6 => {
                // deep nesting, mostly modest, sometimes far past any limit
                let n = [20, 100, 300, 1000, 5000, 50_000][r.below(6)];
                b.splice(
                    at..at,
                    OPENERS[r.below(OPENERS.len())].repeat(n).into_bytes(),
                );
            }
            _ if !b.is_empty() => {
                let (s, e) = (r.below(b.len()), r.below(b.len()));
                let piece = b[s.min(e)..s.max(e)].to_vec();
                b.splice(at..at, piece);
            }
            _ => {}
        }
    }
    String::from_utf8_lossy(&b).into_owned()
}

fn pick<'a>(r: &mut Rng, v: &'a [String]) -> &'a str {
    &v[r.below(v.len())]
}

thread_local!(static SHOWN: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) });

/// A mutated or plain corpus entry.
fn input(r: &mut Rng, v: &[String]) -> String {
    let base = pick(r, v);
    let s = if r.below(5) == 0 {
        base.to_string()
    } else {
        let other = pick(r, v);
        mutate(r, base, other)
    };
    if std::env::var_os("XML_FUZZ_SEED").is_some() {
        eprintln!(
            "input ({} bytes): {:?}",
            s.len(),
            s.chars().take(5000).collect::<String>()
        );
    }
    SHOWN.with(|c| c.borrow_mut().push_str(&format!("{s}\n@@\n")));
    s
}

fn show_nodes(d: &xpath::XDoc, v: &Value) {
    if let Value::Nodes(ns) = v {
        for &n in ns.iter().take(20) {
            std::hint::black_box((d.node_string(n), d.node_dump(n), d.node_xml(n)));
        }
    }
}

fn target_parse(r: &mut Rng, c: &Corpus) {
    let s = input(r, &c.xml);
    for opt in [XmlOption::Document, XmlOption::Content] {
        let mut w = Vec::new();
        if parse(&s, opt, r.below(2) == 0, &mut w).is_ok() {
            // xmlns values are written unescaped, as libxml does, so those need not reparse
            // what parses serializes, and the result parses again
            let out = serialize(&s, opt, true, &mut w).expect("serialize of a parsed value");
            let again = parse(&out, opt, true, &mut w);
            assert!(
                s.contains("xmlns") || again.is_ok(),
                "reparse of serialized {out:?} failed: {:?}",
                again.err().map(|e| e.message.render())
            );
        }
        let _ = xml::is_well_formed(&s, opt, &mut w);
    }
}

fn target_xpath(r: &mut Rng, c: &Corpus) {
    let (doc, expr) = (input(r, &c.xml), input(r, &c.xpath));
    let mut w = Vec::new();
    if let (Ok(d), Ok(x)) = (
        xpath::parse_xpath_input(&doc, &mut w),
        xpath::compile(&expr),
    ) {
        let ns = [
            ("n".to_string(), "u".to_string()),
            ("p".to_string(), "v".to_string()),
        ];
        let n = d.doc.nodes.len();
        for i in 0..n.min(6) {
            let node = XNode::Node(if i == 0 { 0 } else { r.below(n) });
            if let Ok(v) = XPath::eval(&x, &d, &ns, node) {
                show_nodes(&d, &v);
            }
        }
    }
}

fn target_xslt(r: &mut Rng, c: &Corpus) {
    let (sheet, doc) = (input(r, &c.xslt), input(r, &c.xml));
    let mut w = Vec::new();
    if let (Ok(sd), Ok(d)) = (
        xpath::parse_document(&sheet, &mut w),
        xpath::parse_document(&doc, &mut w),
    ) && let Ok(ss) = Stylesheet::compile(&sd)
    {
        let _ = ss.apply(&d, &[("n1", "'v1'"), ("n2", "//*")]);
    }
}

type Target = fn(&mut Rng, &Corpus);

fn run(name: &str, f: Target) {
    let (secs, one) = (
        std::env::var("XML_FUZZ_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok()),
        std::env::var("XML_FUZZ_SEED")
            .ok()
            .and_then(|v| v.parse::<u64>().ok()),
    );
    let t = name.to_string();
    // a hang is not a case that ends: abort, the last-case file names it
    let beat = Arc::new(AtomicU64::new(0));
    let b2 = beat.clone();
    std::thread::spawn(move || {
        let mut seen = (0, Instant::now());
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let n = b2.load(Relaxed);
            if n != seen.0 {
                seen = (n, Instant::now());
            } else if n != u64::MAX && seen.1.elapsed() > 10 * BUDGET {
                eprintln!(
                    "HANG: a case ran over {:?}; see xml-fuzz-last-*.txt",
                    10 * BUDGET
                );
                std::process::abort();
            }
        }
    });
    let h = std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            errors::stack::set_stack_base(STACK);
            let c = corpus();
            let last = format!("{}/xml-fuzz-last-{}.txt", env!("CARGO_TARGET_TMPDIR"), t);
            let base = one.unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos() as u64
                    | 1
            });
            let start = Instant::now();
            let mut fails = Vec::new();
            let mut i = 0u64;
            loop {
                match (secs, one) {
                    (_, Some(_)) if i > 0 => break,
                    (Some(s), _) if start.elapsed().as_secs() >= s => break,
                    (None, None) if i >= CASES => break,
                    _ => {}
                }
                // a failure's seed alone reproduces it
                let seed = if one.is_some() {
                    base
                } else {
                    (base.wrapping_add(i)).wrapping_mul(0x9E3779B97F4A7C15) | 1
                };
                i += 1;
                beat.store(i, Relaxed);
                let _ = std::fs::write(&last, format!("{t} seed {seed}\n"));
                let t0 = Instant::now();
                SHOWN.with(|c| c.borrow_mut().clear());
                let res = catch_unwind(AssertUnwindSafe(|| f(&mut Rng(seed), &c)));
                let shown = SHOWN.with(|c| c.borrow().clone());
                let el = t0.elapsed();
                let clip = |s: &str| s.chars().take(400).collect::<String>();
                if let Err(e) = res {
                    let msg = e
                        .downcast_ref::<String>()
                        .cloned()
                        .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                        .unwrap_or_else(|| "(non-string payload; an error unwound)".into());
                    fails.push(format!(
                        "{t} PANIC seed {seed}: {}\n  input: {:?}",
                        clip(&msg),
                        clip(&shown)
                    ));
                } else if el > BUDGET {
                    fails.push(format!(
                        "{t} SLOW {el:?} seed {seed}\n  input: {:?}",
                        clip(&shown)
                    ));
                }
                if fails.len() >= 5 {
                    break;
                }
            }
            beat.store(u64::MAX, Relaxed);
            eprintln!("{t}: {i} cases");
            fails
        });
    let fails = h.unwrap().join().unwrap();
    assert!(fails.is_empty(), "\n{}", fails.join("\n"));
}

#[test]
fn fuzz_parse() {
    run("parse", target_parse);
}
#[test]
fn fuzz_xpath() {
    run("xpath", target_xpath);
}
#[test]
fn fuzz_xslt() {
    run("xslt", target_xslt);
}
