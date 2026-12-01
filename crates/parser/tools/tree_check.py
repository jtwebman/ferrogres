#!/usr/bin/env python3
"""Compare our raw parse trees with stock 19.0's (debug_print_raw_parse).

    crates/parser/tools/tree_check.py [--show N] [--file name.sql]

For every regression statement that both parsers accept, fetch stock's
nodeToString output of the raw tree and our `{:?}` dump (examples/parse.rs
with TREE=1), normalize both to nested Python values and compare: node and
field names case- and underscore-insensitively, enum variants by ordinal,
locations exactly. Fields only stock has (filled by analysis, always
default in raw trees) are skipped. Prints how many statements differ and
the first difference of the first N of them.
"""
import os, re, struct, subprocess, sys

HERE = os.path.dirname(os.path.abspath(__file__))
CRATE = os.path.dirname(HERE)
sys.argv_saved = sys.argv
src = open(os.path.join(HERE, "stock_check.py")).read().replace("\nmain()\n", "\n")
g = {"__file__": os.path.join(HERE, "stock_check.py"), "__name__": "tree_check"}
sys.argv = ["x", "--all"]
exec(compile(src, "stock_check.py", "exec"), g)
sys.argv = sys.argv_saved

# ---- enum ordinals and field types from our AST source ----
ast_src = open(os.path.join(CRATE, "src/ast.rs")).read() + open(os.path.join(CRATE, "src/ast/utility.rs")).read()
ENUMS = {}
for m in re.finditer(r"pub enum (\w+) \{(.*?)\n\}", ast_src, re.S):
    body = re.sub(r"//[^\n]*", "", m.group(2))
    vs = [v.strip() for v in re.sub(r"#\[default\]", "", body).split(",")]
    vs = [v for v in vs if v]
    if all(re.fullmatch(r"\w+", v) for v in vs):
        ENUMS[m.group(1)] = {v: i for i, v in enumerate(vs)}
FIELD_TYPE = {}
for m in re.finditer(r"pub struct (\w+) \{(.*?)\n\}", ast_src, re.S):
    for f in re.finditer(r"pub (\w+): ([\w<>]+)", m.group(2)):
        t = re.sub(r"^(Option|Box)<(.*)>$", r"\2", f.group(2))
        FIELD_TYPE[(m.group(1), f.group(1))] = t
# enums whose upstream values aren't 0..n
SPECIAL = {
    "SubLinkType": {"Exists": 0, "All": 1, "Any": 2, "Expr": 4, "Array": 6},
    "PartitionRangeDatumKind": {"Minvalue": -1, "Value": 0, "Maxvalue": 1},
    "RepackCommand": {"Cluster": 1, "Repack": 2, "VacuumFull": 3},
    "FunctionParameterMode": {"In": "i", "Out": "o", "InOut": "b", "Variadic": "v", "Table": "t", "Default": "d"},
    "AlterDomainType": {"AlterDefault": "T", "DropNotNull": "N", "SetNotNull": "O", "AddConstraint": "C",
                        "DropConstraint": "X", "ValidateConstraint": "V"},
}
TRANSPARENT = {"Some", "Box"}


def norm_name(n):
    return n.replace("_", "").upper()


def norm_field(f):
    return f.replace("_", "").lower()


# ---- stock nodeToString parser ----
AEXPR_KINDS = ["ANY", "ALL", "DISTINCT", "NOT_DISTINCT", "NULLIF", "IN", "LIKE", "ILIKE", "SIMILAR",
               "BETWEEN", "NOT_BETWEEN", "BETWEEN_SYM", "NOT_BETWEEN_SYM"]
def stock_tokens(s):
    i, n = 0, len(s)
    while i < n:
        c = s[i]
        if c.isspace():
            i += 1
        elif c in "{}()":
            yield c; i += 1
        elif s.startswith("<>", i):
            yield None; i += 2
        elif c == '"':
            j, buf = i + 1, []
            # `"` isn't escaped inside strings: only one before a delimiter ends it.
            while not (s[j] == '"' and (j + 1 == n or s[j + 1].isspace() or s[j + 1] in ")}")):
                if s[j] == "\\":
                    j += 1
                buf.append(s[j]); j += 1
            yield ("q", "".join(buf)); i = j + 1
        else:
            j, buf = i, []
            while j < n and not s[j].isspace() and s[j] not in "{}()":
                if s[j] == "\\":
                    j += 1
                buf.append(s[j]); j += 1
            yield "".join(buf); i = j


def stock_parse(s):
    toks = list(stock_tokens(s))
    pos = 0

    def val():
        nonlocal pos
        t = toks[pos]; pos += 1
        if t == "{":
            name = toks[pos]; pos += 1
            fields = {}
            if name == "A_EXPR":
                fields["kind"] = "0"
            while toks[pos] != "}":
                if toks[pos] == "NULL":  # A_CONST NULL
                    pos += 1; fields["val"] = None; continue
                if name == "A_EXPR" and not toks[pos].startswith(":"):  # kind tag
                    fields["kind"] = str(AEXPR_KINDS.index(toks[pos]) + 1); pos += 1; continue
                f = toks[pos][1:]; pos += 1
                fields[norm_field(f)] = val()
            pos += 1
            if name == "BOOLEXPR":
                fields["boolop"] = str(["and", "or", "not"].index(fields["boolop"]))
            return (norm_name(name), fields)
        if t == "(":
            items = []
            if toks[pos] in ("i", "o", "x"):
                pos += 1
            while toks[pos] != ")":
                items.append(val())
            pos += 1
            return items
        if isinstance(t, tuple):
            return t[1]
        return t
    return val()


# ---- Rust Debug parser ----
RUST_TOK = re.compile(r'\s*(?:(")((?:[^"\\]|\\.)*)"|(-?\d+(?:\.\d+)?(?:e[+-]?\d+)?)|(\w+)|([{}()\[\],:]))')


def rust_unescape(s):
    return re.sub(r"\\(u\{[0-9a-f]+\}|.)", lambda m: chr(int(m.group(1)[2:-1], 16)) if m.group(1).startswith("u{")
                  else {"n": "\n", "t": "\t", "r": "\r", "0": "\0"}.get(m.group(1), m.group(1)), s)


def rust_parse(s):
    toks = []
    for m in RUST_TOK.finditer(s):
        if m.group(1):
            toks.append(("s", rust_unescape(m.group(2))))
        elif m.group(3):
            toks.append(("n", m.group(3)))
        elif m.group(4):
            toks.append(("w", m.group(4)))
        else:
            toks.append(("p", m.group(5)))
    pos = 0

    def peek():
        return toks[pos] if pos < len(toks) else ("p", "")

    def val(struct=None, field=None):
        nonlocal pos
        k, t = toks[pos]; pos += 1
        if k == "s":
            return t
        if k == "n":
            return t
        if k == "p" and t == "[":
            items = []
            while peek() != ("p", "]"):
                items.append(val(struct, field))
                if peek() == ("p", ","):
                    pos += 1
            pos += 1
            return items or None
        if k == "p" and t == "(":  # tuple
            items = []
            while peek() != ("p", ")"):
                items.append(val(struct, field))
                if peek() == ("p", ","):
                    pos += 1
            pos += 1
            return items
        # word
        if t in ("true", "false"):
            return t
        if peek() == ("p", "{"):
            pos += 1
            fields = {}
            while peek() != ("p", "}"):
                fname = toks[pos][1]; pos += 2
                fields[fname] = val(t, fname)
                if peek() == ("p", ","):
                    pos += 1
            pos += 1
            return ("R", t, fields)
        if peek() == ("p", "("):
            pos += 1
            inner = val(struct, field)
            pos += 1  # ')'
            if t in TRANSPARENT:
                return inner
            return ("V", t, inner)
        # unit variant or None
        return ("E", t, struct, field)
    return val()


def enum_value(variant, struct, field):
    ty = FIELD_TYPE.get((struct, field))
    if ty in SPECIAL and variant in SPECIAL[ty]:
        x = SPECIAL[ty][variant]
        return str(ord(x) if isinstance(x, str) else x)  # char enums print as ints
    if ty in ENUMS and variant in ENUMS[ty]:
        return str(ENUMS[ty][variant])
    return variant


VALUE_VARIANTS = {"Integer", "Float", "Boolean", "String", "BitString"}


def ours_norm(v):
    """Rust Debug value -> normalized form comparable with stock."""
    if v is None:
        return None
    if isinstance(v, str):
        return v
    if isinstance(v, list):
        return [ours_norm(x) for x in v]
    tag = v[0]
    if tag == "None":
        return None
    if tag == "E":
        if v[1] == "None":
            e = enum_value("None", v[2], v[3])
            return None if e == "None" else e
        if v[1] == "AStar":
            return ("ASTAR", {})
        return enum_value(v[1], v[2], v[3])
    if tag == "V":
        name, inner = v[1], v[2]
        if name in VALUE_VARIANTS:
            return ours_norm(inner)
        if name == "List":
            return ours_norm(inner)
        return ours_norm(inner)  # enum wrapper (Node::X, Stmt::X, TableRef::X, ...)
    if tag == "R":
        name, fields = v[1], v[2]
        out = {norm_field(f.rstrip("_")): ours_norm(x) for f, x in fields.items()}
        n = norm_name(name)
        if n == "RANGEFUNCTION":
            fs = out.pop("functions") or []
            cs = out.pop("functioncoldeflists") or []
            out["functions"] = [[f, c] for f, c in zip(fs, cs)]
        if n == "CREATEFOREIGNTABLESTMT":
            base = out.pop("base")[1]
            out.update({"base." + k: v for k, v in base.items()})
        if n == "JSONOUTPUT":
            out["returning"] = ("JSONRETURNING", {"format": out.pop("format")})
        if n == "TYPENAME" and out.get("names") is None:
            return None
        if n == "ACONST" and isinstance(out.get("val"), list):
            pass
        return (n, out)
    raise ValueError(v)


def same_scalar(s, o, path=""):
    if s == o:
        return True
    # format_node_dump wraps lines at spaces, also escaped ones inside strings.
    if isinstance(s, str) and isinstance(o, str) and re.sub(r"\s+", " ", s).strip() == re.sub(r"\s+", " ", o).strip():
        return True
    if s is None and o in ("0", "false", None):
        return True
    if s is None and o == "" and path.endswith("COLUMNDEF.colname"):
        return True  # our ColumnDef.colname is "" where upstream has NULL
    if o is None and s in ("0", "false"):
        return True
    if isinstance(s, str) and isinstance(o, str) and len(s) == 1 and o.isdigit() and chr(int(o)) == s:
        return True
    return False


def diff(s, o, path):
    """First difference between stock value s and ours o, or None."""
    if isinstance(o, tuple):
        if not isinstance(s, tuple) or s[0] != o[0]:
            # SelectStmt distinctClause: (<>) means plain DISTINCT
            return f"{path}: stock {short(s)} ours {o[0]}"
        for f, ov in o[1].items():
            if f not in s[1]:
                return f"{path}.{f}: not in stock {s[0]}"
            d = diff(s[1][f], ov, f"{path}.{o[0]}.{f}")
            if d:
                return d
        return None
    if isinstance(o, list) or isinstance(s, list):
        if path.endswith("distinctclause") and s == [None] and o is None:
            return None
        if not isinstance(s, list) or not isinstance(o, list):
            if (s is None and o == []) or (o is None and s == []):
                return None
            return f"{path}: stock {short(s)} ours {short(o)}"
        if len(s) != len(o):
            return f"{path}: list length stock {len(s)} ours {len(o)}"
        for i, (a, b) in enumerate(zip(s, o)):
            d = diff(a, b, f"{path}[{i}]")
            if d:
                return d
        return None
    if same_scalar(s, o, path):
        return None
    return f"{path}: stock {short(s)} ours {short(o)}"


def short(v):
    r = repr(v)
    return r if len(r) < 120 else r[:117] + "..."


def unwrap(d):
    """Undo format_node_dump's line wrapping (lines of at most 78 chars, broken
    at a space that is dropped, or mid-token when the line has no space)."""
    lines = re.split(r"(?<!\\)\n", d)
    if lines and lines[-1] == "":
        lines.pop()
    out = []
    for i, l in enumerate(lines):
        out.append(l)
        if i + 1 < len(lines) and (len(l) < 78 or " " in l[1:]):
            out.append(" ")
    return "".join(out)


def stock_trees(stmts):
    c = g["Conn"]("postgres")
    c.q("DROP DATABASE IF EXISTS ferro_tree_check")
    c.q("CREATE DATABASE ferro_tree_check")
    c = g["Conn"]("ferro_tree_check")
    for q in ("SET client_min_messages = log", "SET debug_print_raw_parse = on",
              "SET debug_pretty_print = off", "SET statement_timeout = '2s'"):
        c.q(q)
    out = []
    for st in stmts:
        c.q("BEGIN")
        b = st.encode() + b"\0"
        c.s.sendall(b"Q" + struct.pack("!i", len(b) + 4) + b)
        tree = None
        while True:
            t = c.read(1); (ln,) = struct.unpack("!i", c.read(4)); body = c.read(ln - 4)
            if t == b"N" and tree is None:
                f = {chr(p[0]): p[1:].decode("utf-8", "replace") for p in body.split(b"\0") if p}
                if f.get("M", "") == "raw parse tree:":
                    tree = unwrap(f.get("D", ""))
            if t == b"Z":
                break
        c.q("ROLLBACK")
        out.append(tree)
    g["Conn"]("postgres").q("DROP DATABASE IF EXISTS ferro_tree_check")
    return out


def our_trees(stmts):
    root = g["ROOT"]
    subprocess.run(["cargo", "build", "-q", "--release", "-p", "parser", "--example", "parse"], cwd=root, check=True)
    exe = os.path.join(root, "target/release/examples/parse")
    res = subprocess.run([exe], input="\0".join(stmts), capture_output=True, text=True, check=True,
                         env={**os.environ, "TREE": "1"}).stdout.split("\n")
    return [l[5:] if l.startswith("TREE\t") else None for l in res[:len(stmts)]]


def main():
    args = sys.argv[1:]
    show = int(args[args.index("--show") + 1]) if "--show" in args else 20
    stmts, _ = g["collect"]()
    if "--file" in args:
        stmts = [x for x in stmts if x[0].startswith(args[args.index("--file") + 1])]
    texts = [s for _, s in stmts]
    ours = our_trees(texts)
    stock = stock_trees(texts)
    compared, bad = 0, []
    for (src, st), s, o in zip(stmts, stock, ours):
        if s is None or o is None:
            continue
        compared += 1
        try:
            sv = stock_parse(s)
            ov = ours_norm(rust_parse(o))
            d = diff(sv, ov, "")
        except Exception as e:  # noqa: BLE001
            d = f"(tool error: {e!r})"
        if d:
            bad.append((src, st, d))
    print(f"compared {compared}, differ {len(bad)}")
    groups = {}
    for src, st, d in bad:
        k = re.sub(r"\[\d+\]", "", d.split(": stock")[0].split(": list")[0].split(": not")[0])
        k = k.split(".")[-3:]
        groups.setdefault(".".join(k), []).append((src, st, d))
    for k, v in sorted(groups.items(), key=lambda x: -len(x[1]))[:40]:
        print(f"{len(v):6} {k}   e.g. {v[0][0]}: {v[0][2][-150:]}")
    for src, st, d in bad[:show]:
        print("----", src); print(st[:300]); print("  ", d)


main()
