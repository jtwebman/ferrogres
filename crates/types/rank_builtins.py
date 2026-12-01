"""Rank internal functions without a Rust impl by regression-suite use.

Regenerates crates/types/BUILTINS_TODO.md:

    python3 -I crates/types/rank_builtins.py > crates/types/BUILTINS_TODO.md

Needs the stock server (scripts/stock-server.sh start; port 54320) for its
template1 catalog. SQL-visible names (function calls, operators, LIKE/ILIKE/
SIMILAR/TRIM keywords, `::type` casts -> typinput/typoutput) found in
upstream/src/test/regress/sql/*.sql map to prosrc. An overload counts in a
file only if the file mentions all its argument types (basic types always
count): crude type inference. Ranked by number of files, then uses.
"done" = implemented since P1-21 started (commit BASE).
"""
import collections, glob, os, re, subprocess

BASE = 'e46d7bb'
repo = os.path.abspath(os.path.join(os.path.dirname(__file__), '..', '..'))
main = subprocess.run(['git', '-C', repo, 'worktree', 'list'], capture_output=True,
                      text=True).stdout.split()[0]
psql = os.environ.get('PSQL', f'{main}/build/pg-install/bin/psql')
sock = os.environ.get('PGSOCK', f'{main}/build/sock')


def q(sql):
    out = subprocess.run([psql, '-h', sock, '-p', '54320', '-U', 'postgres', '-d', 'template1',
                          '-AtF', '\t', '-c', sql], capture_output=True, text=True, check=True)
    return [l.split('\t') for l in out.stdout.splitlines()]


procs = q("select proname, prosrc, proisstrict, proretset, provariadic<>0, "
          "(select string_agg(t::regtype::text, ',') from unnest(proargtypes::oid[]) t) "
          "from pg_proc where prolang = 12")
ops = q("select o.oprname, p.prosrc, o.oprleft::regtype, o.oprright::regtype "
        "from pg_operator o join pg_proc p on p.oid = o.oprcode")
types = q("select t.oid, t.typname, a.prosrc, b.prosrc, c.prosrc, d.prosrc from pg_type t "
          "join pg_proc a on a.oid = t.typinput join pg_proc b on b.oid = t.typoutput "
          "left join pg_proc c on c.oid = t.typreceive left join pg_proc d on d.oid = t.typsend")


def implemented(builtins_rs, lib_rs):
    """Every string literal in builtins.rs, the names in `geo!(fN; ...)`
    lists, plus I/O of types type_io knows."""
    impl = set(re.findall(r'"([a-z_0-9]+)"', builtins_rs))
    for names in re.findall(r'(?:geo|reg)!\(f\d; ([^)]*)\)', builtins_rs):
        impl.update(names.split())
    typoids = set(re.findall(r'pub const \w+: Oid = (\d+);', lib_rs))
    for oid, _, *fns in types:
        if oid in typoids:
            impl.update(f for f in fns if f)
    return impl


def show(rev, path):
    return subprocess.run(['git', '-C', repo, 'show', f'{rev}:{path}'], capture_output=True,
                          text=True).stdout


base = implemented(show(BASE, 'crates/types/src/builtins.rs'), show(BASE, 'crates/types/src/lib.rs'))
# the json/jsonpath registries live in their own files
now = implemented(''.join(open(f'{repo}/crates/types/src/{f}').read() for f in
                          ('builtins.rs', 'json/registry.rs', 'jsonpath/registry.rs', 'tsearch/registry.rs')),
                  open(f'{repo}/crates/types/src/lib.rs').read())

by_name = collections.defaultdict(set)
info, argtypes = {}, collections.defaultdict(set)
for proname, prosrc, strict, retset, variadic, args in procs:
    by_name[proname].add(prosrc)
    argtypes[prosrc].update(a for a in args.split(',') if a)
    info.setdefault(prosrc, (proname, strict, retset, variadic))
by_op = collections.defaultdict(set)
for oprname, prosrc, l, r in ops:
    by_op[oprname].add(prosrc)
    argtypes[prosrc].update(a for a in (l, r) if a != '-')
by_type = collections.defaultdict(set)
for _, typname, tin, tout, *_ in types:
    by_type[typname] |= {tin, tout}
kw = {
    'like': by_op['~~'], 'ilike': by_op['~~*'],
    'similar': by_op['~'] | by_name['similar_to_escape'],
    'trim': by_name['btrim'] | by_name['ltrim'] | by_name['rtrim'],
}
ALWAYS = {'text', 'integer', 'smallint', 'bigint', 'double precision', 'real', 'numeric',
          'boolean', '"char"', 'name', 'unknown', 'cstring', 'internal', 'oid', 'character',
          'character varying', '"any"', 'anyelement', 'anyarray', 'anycompatible',
          'anycompatiblearray', 'anynonarray', 'record', 'integer[]', 'text[]'}
opchars = re.compile(r"[+\-*/<>=~!@#%^&|`?]+")

files, uses = collections.defaultdict(set), collections.Counter()
for path in sorted(glob.glob(f'{repo}/upstream/src/test/regress/sql/*.sql')):
    name = os.path.basename(path)
    text = re.sub(r'--[^\n]*', '', open(path, errors='replace').read())
    nostr = re.sub(r"'(?:[^']|'')*'", "''", text)
    low = text.lower()
    hits = collections.Counter()
    for m in re.finditer(r'\b([a-z_][a-z_0-9]*)\s*\(', low):
        for p in by_name.get(m.group(1), ()):
            hits[p] += 1
    for m in re.finditer(r'\b(like|ilike|similar|trim)\b', low):
        for p in kw[m.group(1)]:
            hits[p] += 1
    for m in opchars.finditer(nostr):
        for p in by_op.get(m.group(0), ()):
            hits[p] += 1
    for m in re.finditer(r'(?:::\s*|\bcast\s*\(.*?\bas\s+)([a-z_][a-z_0-9]*)', low):
        for p in by_type.get(m.group(1), ()):
            hits[p] += 1

    def mentioned(t):
        if t in ALWAYS or (t.startswith('any') and 'range' not in t and t != 'anyenum'):
            return True
        word = t.strip('"').split(' ')[0].split('[')[0]
        return re.search(r'\b' + re.escape(word) + r'\b', low) is not None
    for p, n in hits.items():
        if all(mentioned(t) for t in argtypes[p]):
            files[p].add(name)
            uses[p] += n

rows = [(len(files[p]), uses[p], p) for p in uses if p in info and p not in base]
rows.sort(key=lambda r: (-r[0], -r[1], r[2]))
missing = {p for p in info if p not in now}
done = [p for p in info if p in now and p not in base]
limit = int(os.environ.get('LIMIT', 300))
print('# Built-ins to implement, ranked by regression use\n')
print(f'Generated by `crates/types/rank_builtins.py` (see its docstring for the method). '
      f'Internal functions (by prosrc) still without a Rust impl: **{len(missing)}** of '
      f'{len(info)}; implemented since P1-21 started: **{len(done)}**. '
      f'Flags: nonstrict / srf / variadic need executor support beyond `types::Builtin`.\n')
print('''Not doable inside `types::Builtin` (strict, fixed arity, non-NULL result) or
blocked elsewhere:

- **executor**: SRFs (`generate_series_*`, `string_to_table`, `unnest`, `regexp_matches`);
  NULL results (`numeric_scale`, `numeric_min_scale`; date/time ones are in `types::builtin_full`);
  non-strict / variadic "any"
  (`text_format` -> call `types::text_format` with `FormatArg`s, `concat`, `concat_ws`,
  `quote_nullable`, `num_nulls`, legacy `similar_escape`).
- **session/catalog/GUC**: `pg_input_is_valid`/`pg_input_error_info`, `current_setting`,
  `set_config`, `random`/`setseed` (per-session PRNG), `current_database`,
  `pg_backend_pid`, `version`, `reg*` I/O, `format_type`, `pg_get_*def`.
- **other types**: ranges, enums; tsearch functions needing a configuration are in `types::tsearch::registry::builtin_ts`. **session state**: `uuidv7` (per-session
  clock: call `types::uuid::uuidv7*` with a `UuidV7Clock`), `pg_current_xact_id`, `pg_xact_status`, `age`.
- **big pieces**: regex (Spencer engine port), `to_char`/`to_number` (formatting.c),
  encoding conversion (`convert_to/from`, `length_in_encoding`), Unicode normalization,
  `gamma`/`lgamma`/`erf`/`erfc` (no stable Rust std; need a libm port).
''')
print('| # | prosrc | SQL name | flags | files | uses | status |')
print('|---|---|---|---|---|---|---|')
for i, (nf, nu, p) in enumerate(rows[:limit], 1):
    proname, strict, retset, variadic = info[p]
    flags = ','.join(f for f, on in (('nonstrict', strict == 'f'), ('srf', retset == 't'),
                                     ('variadic', variadic == 't')) if on)
    print(f'| {i} | `{p}` | {proname} | {flags} | {nf} | {nu} | {"done" if p in now else ""} |')
