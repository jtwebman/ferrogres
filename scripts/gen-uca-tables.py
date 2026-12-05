#!/usr/bin/env python3
"""Generate crates/uca/src/tables.rs: the CLDR root collation (what ICU's root, "und",
uses) for the Unicode Collation Algorithm, plus the canonical decompositions and
combining classes its NFD step needs.

Inputs (public Unicode data, not checked in) in build/cldr/:
  allkeys_CLDR.txt   CLDR common/uca of the CLDR release bundled with the ICU stock links
  FractionalUCA.txt  same directory: Unified_Ideograph ranges and the implicit-weight
                     scripts (Tangut, Nushu, Khitan, ...) that allkeys_CLDR.txt leaves out
  UnicodeData.txt    the UCD of the same Unicode version (combining classes)

  B=https://raw.githubusercontent.com/unicode-org/cldr/release-49/common/uca
  curl -o build/cldr/allkeys_CLDR.txt $B/allkeys_CLDR.txt   (same for FractionalUCA.txt)
  curl -o build/cldr/UnicodeData.txt https://www.unicode.org/Public/18.0.0/ucd/UnicodeData.txt
  python3 scripts/gen-uca-tables.py

  <lang>.xml         common/collation/<lang>.xml of the same release, for each language in
                     TAILORED below: their tailoring rules (ICU rule syntax, applied over
                     root at run time by the uca crate)

  C=https://raw.githubusercontent.com/unicode-org/cldr/release-49/common/collation
  for l in da de es fi sv tr; do curl -o build/cldr/$l.xml $C/$l.xml; done

The conformance file CollationTest_CLDR_NON_IGNORABLE.txt from the same directory, if
present in build/cldr/, is checked by the uca crate's tests.
"""
import os
import re
import xml.etree.ElementTree as ET

# Languages whose CLDR tailorings are compiled in (others sort in root order).
TAILORED = ["da", "de", "es", "fi", "sv", "tr"]

root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
src = os.path.join(root, "build/cldr")
out = os.path.join(root, "crates/uca/src/tables.rs")

CE_RE = re.compile(r"\[[.*]([0-9A-F]+)\.([0-9A-F]+)\.([0-9A-F]+)\]")


def pack(p, s, t):
    assert p < 0x10000 and s < 0x800 and t < 0x20, (p, s, t)
    return p << 16 | s << 5 | t


# --------------------------------------------------------------- FractionalUCA
fu = open(os.path.join(src, "FractionalUCA.txt")).read()
# CLDR root (and so ICU) orders the Unified_Ideographs by radical-stroke (the
# [radical N=...:list] lines, in order), not by UCA's implicit code point
# weights: rank r gets (FB40 + r >> 15, 8000 | r & 7FFF), after every other
# script (Tangut, ... at FB00-FB3F) and before unassigned code points (FBC0).
han_order = []
for m in re.finditer(r"^\[radical [^=\n]+=[^:\n]*:([^\n]*)\]$", fu, re.M):
    s, i = m.group(1), 0
    while i < len(s):
        if i + 2 < len(s) and s[i + 1] == "-":
            han_order.extend(range(ord(s[i]), ord(s[i + 2]) + 1))
            i += 3
        else:
            han_order.append(ord(s[i]))
            i += 1
han_rank = {c: r for r, c in enumerate(han_order)}
assert len(han_rank) == len(han_order) and len(han_order) >> 15 < 0x40
ideo = re.search(r"^\[Unified_Ideograph ([^\]]*)\]", fu, re.M).group(1).split()
for r in ideo:
    a, _, b = r.partition("..")
    assert all(c in han_rank for c in range(int(a, 16), int(b or a, 16) + 1))


def han_ces(w):
    """Remap allkeys' implicit Han weight pairs (FB40/FB80 + code point) to ranks."""
    out = []
    for c in w:
        p = c >> 16
        if out and 0x8000 <= p and c & 0xFFFF == 0 and 0xFB40 <= out[-1] >> 16 < 0xFBC0:
            base = out[-1] >> 16
            cp = (base - (0xFB40 if base < 0xFB80 else 0xFB80)) << 15 | (p & 0x7FFF)
            r = han_rank[cp]
            out[-1] = pack(0xFB40 + (r >> 15), (out[-1] >> 5) & 0x7FF, out[-1] & 0x1F)
            c = pack(0x8000 | (r & 0x7FFF), 0, 0)
        out.append(c)
    return out


# ---------------------------------------------------------------- allkeys_CLDR
ces = []
variable_top = 0
single = {}
contractions = {}
version = None
for line in open(os.path.join(src, "allkeys_CLDR.txt")):
    if line.startswith("@version"):
        version = line.split()[1]
    line = line.split("#")[0].strip()
    if not line or line[0] == "@":
        continue
    k, v = line.split(";")
    cps = tuple(int(x, 16) for x in k.split())
    w = han_ces([pack(*(int(x, 16) for x in m)) for m in CE_RE.findall(v)])
    for m in re.finditer(r"\[\*([0-9A-F]+)", v):
        variable_top = max(variable_top, int(m.group(1), 16))
    assert 0 < len(w) < 256
    ref = len(ces) << 8 | len(w)
    ces.extend(w)
    if len(cps) == 1:
        single[cps[0]] = ref
    else:
        contractions[cps] = ref

han = []  # (first, last, rank of first), sorted by code point
for c in sorted(han_rank):
    if han and han[-1][1] + 1 == c and han[-1][2] + c - han[-1][0] == han_rank[c]:
        han[-1] = (han[-1][0], c, han[-1][2])
    else:
        han.append((c, c, han_rank[c]))
implicit = []  # (first, last, base, origin): (base, cp - origin)
# Scripts with their own implicit base (UCA's @implicitweights): the entries
# FractionalUCA has and allkeys_CLDR.txt doesn't, shown with their DUCET weights.
extra = []
for m in re.finditer(r"^([0-9A-F]+);[^#\n]*#[^\[\n]*\[([0-9A-F]{4})\.0020\.0002\]\[([0-9A-F]{4})\.0000\.0000\]", fu, re.M):
    cp = int(m.group(1), 16)
    if cp not in single:
        extra.append((cp, int(m.group(2), 16), int(m.group(3), 16)))
extra.sort()
for cp, base, lo in extra:
    origin = cp - (lo - 0x8000)
    if implicit and implicit[-1][2] == base and implicit[-1][3] == origin and implicit[-1][1] + 1 == cp:
        implicit[-1] = (implicit[-1][0], cp, base, origin)
    else:
        implicit.append((cp, cp, base, origin))
implicit.sort()
for x, y in zip(implicit, implicit[1:]):
    assert x[1] < y[0]

# ----------------------------------------------------------------- UnicodeData
ccc = []
canon = {}
for line in open(os.path.join(src, "UnicodeData.txt")):
    f = line.split(";")
    cp = int(f[0], 16)
    if int(f[3]):
        ccc.append((cp, int(f[3])))
    if f[5] and not f[5].startswith("<"):
        assert cp in single, "precomposed %04X: no table entry, needs decomposing" % cp
        canon[cp] = [int(x, 16) for x in f[5].split()]


def full(cp):
    return [y for x in canon[cp] for y in (full(x) if x in canon else [x])]


# full canonical decompositions (tailored collators work on NFD text, which
# gives tailorings ICU's canonical closure)
decomp = sorted((cp, full(cp)) for cp in canon)

# ------------------------------------------------------------------ tailorings
tailorings = []  # (language, collation type, rules)
for lang in TAILORED:
    for c in ET.parse(os.path.join(src, lang + ".xml")).getroot().iter("collation"):
        if c.get("type") == "search" or c.get("alt"):
            continue
        lines = [l.split("#")[0].strip() for l in (c.findtext("cr") or "").splitlines()]
        rules = " ".join(l for l in lines if l)
        if "[import" not in rules and "[reorder" not in rules:  # not supported
            tailorings.append((lang, c.get("type"), rules))
tailorings.sort()

# ---------------------------------------------------------------------- output


def arr(name, ty, items, fmt, per=8):
    lines = [f"pub static {name}: &[{ty}] = &["]
    for i in range(0, len(items), per):
        lines.append("    " + " ".join(fmt(x) + "," for x in items[i : i + per]))
    lines.append("];")
    return "\n".join(lines) + "\n\n"


with open(out, "w") as f:
    f.write("// @generated by scripts/gen-uca-tables.py from CLDR 49 common/uca (allkeys_CLDR.txt,\n")
    f.write("// FractionalUCA.txt) and UnicodeData.txt; do not edit.\n\n")
    f.write(f'pub const UCA_VERSION: &str = "{version}";\n\n')
    f.write("/// The last primary weight of the variable elements (spaces and punctuation:\n")
    f.write("/// CLDR root's maxVariable=punct); variable ones are above 0x200.\n")
    f.write(f"pub const VARIABLE_TOP: u32 = 0x{variable_top:04X};\n\n")
    f.write("/// CLDR tailorings (language, type, ICU rules), sorted.\n")
    f.write(arr("TAILORINGS", "(&str, &str, &str)", tailorings,
                lambda x: "(%s, %s, %s)" % tuple('"' + v.replace("\\", "\\\\").replace('"', '\\"') + '"' for v in x), 1))
    f.write("/// Collation elements: primary << 16 | secondary << 5 | tertiary.\n")
    f.write(arr("CES", "u32", ces, lambda x: "0x%08X" % x))
    f.write("/// (code point, index into CES << 8 | count), sorted.\n")
    f.write(arr("SINGLE", "(u32, u32)", sorted(single.items()), lambda x: "(0x%04X, 0x%X)" % x, 6))
    f.write("/// (code points, index into CES << 8 | count), sorted.\n")
    f.write(arr("CONTRACTIONS", "(&[u32], u32)", sorted(contractions.items()),
                lambda x: "(&[%s], 0x%X)" % (", ".join("0x%04X" % c for c in x[0]), x[1]), 3))
    f.write("/// Implicit weights of the scripts with their own base (first, last, base,\n")
    f.write("/// origin): (base, cp - origin).\n")
    f.write(arr("IMPLICIT", "(u32, u32, u16, u32)", implicit, lambda x: "(0x%04X, 0x%04X, 0x%04X, 0x%04X)" % x, 4))
    f.write("/// Radical-stroke rank of the Unified_Ideographs (first, last, rank of first):\n")
    f.write("/// weights (FB40 + rank >> 15, rank & 0x7FFF).\n")
    f.write(arr("HAN", "(u32, u32, u32)", han, lambda x: "(0x%X, 0x%X, %d)" % x, 6))
    f.write("/// Full canonical decompositions, sorted.\n")
    f.write(arr("DECOMP", "(u32, &[u32])", decomp,
                lambda x: "(0x%04X, &[%s])" % (x[0], ", ".join("0x%04X" % c for c in x[1])), 3))
    f.write("/// Canonical combining classes other than 0, sorted.\n")
    f.write(arr("CCC", "(u32, u8)", ccc, lambda x: "(0x%04X, %d)" % x, 8))
print(len(ces), len(single), len(contractions), len(implicit), len(han), len(ccc))
