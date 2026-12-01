#!/usr/bin/env python3
"""Differential check of our grammar against a stock 19.0 server.

    crates/parser/tools/stock_check.py [--write] [--show CATEGORY [N]]

1. Splits upstream's regression .sql files into statements (roughly as psql
   does) and keeps the phase-1 subset (SELECT/VALUES/TABLE, INSERT, UPDATE,
   DELETE, CREATE/DROP TABLE, transaction statements, SET/RESET/SHOW), plus
   the one-per-line statements in tools/cases.sql.
2. Runs each on the stock server (scripts/stock-server.sh start) as
   BEGIN; <stmt>; ROLLBACK in a scratch database `ferro_parser_check`, and
   through our parser (examples/parse.rs).
3. Prints how often the two agree. Categories:
     match_ok      we parse, stock had no syntax error
     match_err     same syntax error message and cursor position
     mismatch_err  both report a syntax error, but differently   <- bug or unsupported
     we_reject     only we report a syntax error                 <- unsupported, or bug
     we_accept     only stock reports a syntax error             <- bug (or analysis-time 42601)
4. --write regenerates tests/corpus.sql and tests/stock_cases.txt.

A minimal wire-protocol client is included so no Python driver is needed.
"""
import glob, json, os, re, socket, struct, subprocess, sys

HERE = os.path.dirname(os.path.abspath(__file__))
CRATE = os.path.dirname(HERE)
ROOT = os.path.dirname(os.path.dirname(CRATE))
COMMON = subprocess.run(["git", "-C", ROOT, "rev-parse", "--git-common-dir"],
                        capture_output=True, text=True).stdout.strip()
MAIN = os.path.dirname(os.path.abspath(os.path.join(ROOT, COMMON)))
SOCK = os.environ.get("PGSOCK", os.path.join(MAIN, "build/sock/.s.PGSQL.54320"))
REGRESS = os.path.join(ROOT, "upstream/src/test/regress/sql")
SEP = "-- next"
FIRST = {"select", "values", "table", "insert", "update", "delete", "begin", "start",
         "commit", "end", "rollback", "abort", "savepoint", "release", "set", "reset",
         "show", "("}
DDL = re.compile(r"(?is)(create\s+((global|local)\s+)?(temp|temporary|unlogged\s+)?\s*table\s+(?!.*\bas\b)"
                 r"|drop\s+(table|sequence|view|index|materialized\s+view|foreign\s+table|collation"
                 r"|conversion|statistics)\b)")
# 42601 errors raised after parsing (by analysis or execution), not by gram.y
NOT_GRAMMAR = ("jsonpath", "NO INHERIT decl", "too many dotted names", "DEFAULT is not allowed",
               "each UNION query", "conflicting NULL/NOT NULL", "tsvector", "RN", "argument name",
               "positional argument", "surrogate pair", "invalid Unicode escape", "LAST is allowed",
               "is not allowed in root", "conflicting not-null")


class Conn:
    def __init__(self, db):
        self.s = socket.socket(socket.AF_UNIX)
        self.s.connect(SOCK)
        body = struct.pack("!i", 196608) + b"user\0postgres\0database\0" + db.encode() + b"\0\0"
        self.s.sendall(struct.pack("!i", len(body) + 4) + body)
        self.wait()

    def read(self, n):
        b = b""
        while len(b) < n:
            c = self.s.recv(n - len(b))
            if not c:
                raise EOFError
            b += c
        return b

    def wait(self):
        err = None
        while True:
            t = self.read(1)
            (ln,) = struct.unpack("!i", self.read(4))
            b = self.read(ln - 4)
            if t == b"E":
                err = {chr(p[0]): p[1:].decode("utf-8", "replace") for p in b.split(b"\0") if p}
            if t == b"Z":
                return err

    def q(self, sql):
        b = sql.encode() + b"\0"
        self.s.sendall(b"Q" + struct.pack("!i", len(b) + 4) + b)
        return self.wait()


def split(text):
    """psql-ish statement splitting: quotes, dollar quotes, comments, parens,
    and backslash meta-commands (which end a statement; such statements are flagged)."""
    stmts, buf, line0 = [], [], None
    i, n, depth, line = 0, len(text), 0, 1
    while i < n:
        c = text[i]
        if c == "\n":
            line += 1
        if line0 is None and not c.isspace():
            line0 = line
        if text.startswith("--", i):
            j = text.find("\n", i)
            j = n if j < 0 else j
            buf.append(text[i:j]); i = j; continue
        if text.startswith("/*", i):
            d, j = 0, i
            while j < n:
                if text.startswith("/*", j): d += 1; j += 2; continue
                if text.startswith("*/", j):
                    d -= 1; j += 2
                    if d == 0: break
                    continue
                if text[j] == "\n": line += 1
                j += 1
            buf.append(text[i:j]); i = j; continue
        if c in "'\"":
            esc = c == "'" and i > 0 and text[i - 1] in "eE"
            j = i + 1
            while j < n:
                if esc and text[j] == "\\": j += 2; continue
                if text[j] == c:
                    if j + 1 < n and text[j + 1] == c: j += 2; continue
                    break
                j += 1
            seg = text[i:j + 1]; line += seg.count("\n")
            buf.append(seg); i = j + 1; continue
        if c == "$":
            m = re.match(r"\$([A-Za-z_][A-Za-z_0-9]*)?\$", text[i:])
            if m and not (i > 0 and (text[i - 1].isalnum() or text[i - 1] == "_")):
                tag = m.group(0)
                j = text.find(tag, i + len(tag))
                j = n if j < 0 else j + len(tag)
                seg = text[i:j]; line += seg.count("\n")
                buf.append(seg); i = j; continue
        if c == "\\":
            j = text.find("\n", i)
            j = n if j < 0 else j
            s = "".join(buf).strip()
            if s: stmts.append((line0, s, True))
            buf, line0, depth = [], None, 0
            i = j; continue
        if c == "(": depth += 1
        if c == ")": depth = max(0, depth - 1)
        if c == ";" and depth == 0:
            s = "".join(buf).strip()
            if s: stmts.append((line0, s, False))
            buf, line0 = [], None
            i += 1; continue
        buf.append(c); i += 1
    return stmts


def in_subset(s):
    body = re.sub(r"/\*.*?\*/", "", re.sub(r"--[^\n]*", "", s), flags=re.S).strip()
    m = re.match(r"\(|[A-Za-z_]+", body)
    w = m.group(0).lower() if m else ""
    ok = bool(DDL.match(body)) if w in ("create", "drop") else w in FIRST
    return ok and not re.search(r"(?<![:\w]):['\"A-Za-z_{]", s) and "\0" not in s and "\t" not in s


def collect():
    stmts = []
    for f in sorted(glob.glob(os.path.join(REGRESS, "*.sql"))):
        for line, s, meta in split(open(f, encoding="utf-8", errors="replace").read()):
            if not meta and in_subset(s):
                stmts.append((f"{os.path.basename(f)}:{line}", s))
    cases = [("cases.sql", l) for l in open(os.path.join(HERE, "cases.sql")).read().split("\n") if l.strip()]
    return stmts, cases


def run_stock(stmts):
    c = Conn("postgres")
    c.q("DROP DATABASE IF EXISTS ferro_parser_check")
    c.q("CREATE DATABASE ferro_parser_check")
    c = Conn("ferro_parser_check")
    c.q("SET statement_timeout = '2s'")
    out = []
    for _, st in stmts:
        c.q("BEGIN")
        e = c.q(st)
        c.q("ROLLBACK")
        out.append(None if e is None else (e.get("C"), e.get("M"), int(e.get("P", "0"))))
    Conn("postgres").q("DROP DATABASE IF EXISTS ferro_parser_check")
    return out


def run_ours(stmts):
    subprocess.run(["cargo", "build", "-q", "--release", "-p", "parser", "--example", "parse"],
                   cwd=ROOT, check=True)
    exe = os.path.join(ROOT, "target/release/examples/parse")
    out = subprocess.run([exe], input="\0".join(s for _, s in stmts), capture_output=True,
                         text=True, check=True).stdout.split("\n")
    res = []
    for o in out[:len(stmts)]:
        if o == "OK":
            res.append(None)
        else:
            _, m, p = o.split("\t")
            res.append((m.replace("\\n", "\n"), int(p)))
    return res


def grammar_error(s):
    """A stock error that gram.y (or scan.l) raised: (message, position) or None."""
    if s is None:
        return None
    code, msg, pos = s
    if code == "42601" and not any(x in msg for x in NOT_GRAMMAR):
        return (msg, pos)
    if msg.startswith(("precision for type float", "current database cannot be changed")):
        return (msg, pos)
    return None


def main():
    args = sys.argv[1:]
    stmts, cases = collect()
    allst = stmts + cases
    stock = run_stock(allst)
    ours = run_ours(allst)
    cats = {k: [] for k in ("match_ok", "match_err", "mismatch_err", "we_reject", "we_accept")}
    for i, (s, o) in enumerate(zip(stock, ours)):
        g = grammar_error(s)
        if o is None:
            cats["match_ok" if g is None else "we_accept"].append(i)
        elif g is None:
            cats["we_reject"].append(i)
        else:
            cats["match_err" if g == o else "mismatch_err"].append(i)
    for k, v in cats.items():
        print(f"{k:13} {len(v)}")
    if "--show" in args:
        k = args[args.index("--show") + 1]
        lim = int(args[args.index("--show") + 2]) if len(args) > args.index("--show") + 2 else 30
        for i in cats[k][:lim]:
            print("----", allst[i][0]); print(allst[i][1][:400])
            print("  ours :", ours[i]); print("  stock:", stock[i])
    if "--write" in args:
        write(stmts, cases, stock, ours, len(stmts))


def write(stmts, cases, stock, ours, nreg):
    seen, corpus = set(), []
    for i, (src, st) in enumerate(stmts):
        if st not in seen and SEP not in st and len(st) <= 600 and ours[i] is None and grammar_error(stock[i]) is None:
            seen.add(st)
            corpus.append((src, st))
    corpus = corpus[::max(1, len(corpus) // 2500)]
    with open(os.path.join(CRATE, "tests/corpus.sql"), "w") as f:
        f.write("-- Statements from upstream src/test/regress/sql (REL_19_0) that stock 19.0\n"
                "-- parses without a syntax error. Generated by tools/stock_check.py --write.\n")
        for src, st in corpus:
            f.write(f"{SEP} {src}\n{st}\n")
    lines = []
    for j, (_, st) in enumerate(cases):
        g = grammar_error(stock[nreg + j])
        if g is None and ours[nreg + j] is not None:
            continue  # unsupported syntax; not a stock case yet
        lines.append(f"{st}\tOK" if g is None else f"{st}\t{g[0]}\t{g[1]}")
    for i, (_, st) in enumerate(stmts):  # regress syntax errors we reproduce
        g = grammar_error(stock[i])
        if g is not None and g == ours[i] and "\n" not in st:
            lines.append(f"{st}\t{g[0]}\t{g[1]}")
    with open(os.path.join(CRATE, "tests/stock_cases.txt"), "w") as f:
        f.write("# <sql> TAB OK, or <sql> TAB <error message> TAB <cursor position>, as\n"
                "# reported by a stock 19.0 server. Generated by tools/stock_check.py --write.\n")
        f.write("".join(l + "\n" for l in dict.fromkeys(lines)))
    print("wrote", len(corpus), "corpus statements,", len(lines), "stock cases")


main()
