//! Random query generator for `qfuzz` (the random-query differential
//! fuzzer): a fixed schema ([`schema_sql`]) and seeded random SELECTs over
//! it whose result is fully defined, so any difference between two servers
//! is a bug:
//! - no volatile functions, no float arithmetic or float aggregates;
//! - LIMIT/OFFSET and DISTINCT ON only under an ORDER BY over every output
//!   column (ties are then identical rows), window functions only where
//!   peers can't change the result (rank, RANGE frames, whole partitions);
//! - every numeric expression has scale 2, so equal values print alike
//!   (which of `1.0`/`1.00` a GROUP BY or UNION keeps is undefined);
//! - text columns use the C collation;
//! - no runtime errors that depend on evaluation order (no division by
//!   zero, overflow, text casts, multi-row scalar subqueries).
//!
//! Queries are small trees ([`Query`]) so a failing one can be
//! delta-reduced ([`Query::variants`]).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ty {
    Int,
    Big,
    Num,
    Text,
    Bool,
    Date,
    Ts,
}
use Ty::*;

const TYS: [Ty; 7] = [Int, Big, Num, Text, Bool, Date, Ts];

impl Ty {
    /// A plain non-NULL literal, used by the reducer.
    fn simple(self) -> &'static str {
        match self {
            Int => "1",
            Big => "1::int8",
            Num => "1.00",
            Text => "'a'",
            Bool => "true",
            Date => "DATE '2024-01-01'",
            Ts => "TIMESTAMP '2024-01-01 00:00:00'",
        }
    }
}

/// splitmix64: small, seedable, good enough for test generation.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed)
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
    pub fn chance(&mut self, pct: u64) -> bool {
        self.next_u64() % 100 < pct
    }
    pub fn pick<T: Clone>(&mut self, xs: &[T]) -> T {
        xs[self.below(xs.len())].clone()
    }
}

// ---------------------------------------------------------------- schema

/// Every table has these columns (the partitioned `p` too).
const COLS: [(&str, Ty); 8] = [
    ("id", Int),
    ("a", Int),
    ("b", Big),
    ("n", Num),
    ("s", Text),
    ("f", Bool),
    ("d", Date),
    ("ts", Ts),
];

/// (name, rows, NULL percentage, spread of `a`): `t3` is NULL-heavy, `t2`
/// and `t4` have many duplicates, `e` is empty, `p` is range-partitioned.
const TABLES: [(&str, usize, u64, i64); 6] = [
    ("t1", 60, 10, 24),
    ("t2", 40, 20, 8),
    ("t3", 30, 50, 6),
    ("t4", 6, 0, 3),
    ("e", 0, 0, 1),
    ("p", 80, 15, 30),
];

const TEXTS: [&str; 10] = [
    "''", "'a'", "'A'", "'ab'", "'abc'", "'b'", "'ba'", "'z'", "' a'", "'a%'",
];
const DATES: [&str; 8] = [
    "1999-12-31",
    "2000-01-01",
    "2023-12-31",
    "2024-01-01",
    "2024-01-02",
    "2024-01-15",
    "2024-02-29",
    "2024-03-01",
];
const TIMES: [&str; 4] = ["00:00:00", "12:30:00", "23:59:59.5", "06:00:00"];
const BIGS: [&str; 6] = ["0", "1", "42", "10000000000", "-5000000000", "123456789012"];

fn num_lit(cents: i64) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    format!("{sign}{}.{:02}", cents.abs() / 100, cents.abs() % 100)
}

/// SQL that (re)creates schema `qf` with the fuzz tables, loaded with
/// fixed pseudo-random data, indexed and analyzed. Run it with
/// `search_path = qf`.
pub fn schema_sql() -> String {
    let mut out = String::from("DROP SCHEMA IF EXISTS qf CASCADE;\nCREATE SCHEMA qf;\n");
    let cols = "id int4, a int4, b int8, n numeric(10,2), s text COLLATE \"C\", f bool, d date, ts timestamp";
    let mut rng = Rng::new(20_241_206);
    for (name, rows, nulls, spread) in TABLES {
        match name {
            "t1" | "t2" => out += &format!("CREATE TABLE {name} ({cols}, PRIMARY KEY (id));\n"),
            "p" => {
                out += &format!("CREATE TABLE p ({cols}) PARTITION BY RANGE (a);\n");
                out += "CREATE TABLE p_neg PARTITION OF p FOR VALUES FROM (MINVALUE) TO (0);\n";
                out += "CREATE TABLE p_low PARTITION OF p FOR VALUES FROM (0) TO (10);\n";
                out += "CREATE TABLE p_high PARTITION OF p FOR VALUES FROM (10) TO (20);\n";
                out += "CREATE TABLE p_def PARTITION OF p DEFAULT;\n";
            }
            _ => out += &format!("CREATE TABLE {name} ({cols});\n"),
        }
        if rows == 0 {
            continue;
        }
        let mut vals = Vec::new();
        for r in 0..rows {
            let null = |rng: &mut Rng, v: String| {
                if rng.chance(nulls) {
                    "NULL".to_string()
                } else {
                    v
                }
            };
            let id = if matches!(name, "t1" | "t2") {
                (r + 1).to_string()
            } else {
                let v = (rng.below(rows) + 1).to_string();
                null(&mut rng, v)
            };
            let a = rng.below(spread as usize) as i64 - spread / 4;
            let b = rng.pick(&BIGS).to_string();
            let n = num_lit((rng.below(40) as i64 - 15) * 25);
            let s = rng.pick(&TEXTS).to_string();
            let f = rng.pick(&["true", "false"]).to_string();
            let d = format!("'{}'", rng.pick(&DATES));
            let ts = format!("'{} {}'", rng.pick(&DATES), rng.pick(&TIMES));
            let row = [
                id,
                null(&mut rng, a.to_string()),
                null(&mut rng, b),
                null(&mut rng, n),
                null(&mut rng, s),
                null(&mut rng, f),
                null(&mut rng, d),
                null(&mut rng, ts),
            ];
            vals.push(format!("({})", row.join(", ")));
        }
        out += &format!("INSERT INTO {name} VALUES\n  {};\n", vals.join(",\n  "));
    }
    out += "CREATE INDEX t1_a ON t1 (a);\nCREATE INDEX t1_s ON t1 (s);\n";
    out += "CREATE INDEX t2_ab ON t2 (a, b);\nCREATE INDEX t3_d ON t3 (d);\n";
    out += "CREATE UNIQUE INDEX t4_id ON t4 (id);\nCREATE INDEX p_a ON p (a);\n";
    out += "ANALYZE t1, t2, t3, t4, e, p;\n";
    out
}

// ---------------------------------------------------------------- trees

#[derive(Clone, Debug)]
pub enum Expr {
    /// Column reference or literal.
    Leaf(Ty, String),
    /// Text with sub-expressions and subqueries spliced in.
    Node(Ty, Vec<Part>),
}

#[derive(Clone, Debug)]
pub enum Part {
    S(String),
    E(Expr),
    /// A subquery, rendered in parentheses.
    Q(Box<Query>),
}

impl From<&str> for Part {
    fn from(s: &str) -> Part {
        Part::S(s.into())
    }
}
impl From<String> for Part {
    fn from(s: String) -> Part {
        Part::S(s)
    }
}
impl From<Expr> for Part {
    fn from(e: Expr) -> Part {
        Part::E(e)
    }
}
impl From<Query> for Part {
    fn from(q: Query) -> Part {
        Part::Q(Box::new(q))
    }
}

macro_rules! node {
    ($ty:expr; $($p:expr),* $(,)?) => { Expr::Node($ty, vec![$(Part::from($p)),*]) };
}

#[derive(Clone, Debug)]
pub struct Query {
    pub ctes: Vec<Cte>,
    pub body: Body,
    /// ORDER BY every output column (rows compare in order).
    pub order: bool,
    /// Per-column bits: DESC (bit 2i), NULLS FIRST/LAST flipped (bit 2i+1).
    pub dirs: u64,
    /// Rendered only under `order`.
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct Cte {
    pub name: String,
    pub mat: Option<bool>,
    /// A `WITH RECURSIVE` counter CTE (its variants are not reduced: they could loop).
    pub rec: bool,
    pub q: Query,
}

#[derive(Clone, Debug)]
pub enum Body {
    Select(Box<Select>),
    SetOp(&'static str, Box<Query>, Box<Query>),
}

#[derive(Clone, Debug)]
pub struct Select {
    /// 0 none, 1 DISTINCT, 2 DISTINCT ON (1) (only under the query's ORDER BY).
    pub distinct: u8,
    pub items: Vec<Expr>,
    pub from: Vec<FromItem>,
    pub filter: Option<Expr>,
    /// Kind (0 plain, 1 ROLLUP, 2 CUBE, 3 GROUPING SETS) and keys.
    pub group: Option<(u8, Vec<Expr>)>,
    pub having: Option<Expr>,
}

#[derive(Clone, Debug)]
pub enum FromItem {
    /// Table or CTE name, alias.
    Rel(String, String),
    /// Subquery, alias, LATERAL.
    Sub(Box<Query>, String, bool),
    /// Kind (`JOIN`, `LEFT JOIN`, ...), left, right, ON (none: CROSS or `ON true`).
    Join(&'static str, Box<FromItem>, Box<FromItem>, Option<Expr>),
}

// ---------------------------------------------------------------- rendering

impl Expr {
    pub fn ty(&self) -> Ty {
        match self {
            Expr::Leaf(t, _) | Expr::Node(t, _) => *t,
        }
    }
    fn write(&self, o: &mut String) {
        match self {
            Expr::Leaf(_, s) => o.push_str(s),
            Expr::Node(_, parts) => {
                for p in parts {
                    match p {
                        Part::S(s) => o.push_str(s),
                        Part::E(e) => e.write(o),
                        Part::Q(q) => {
                            o.push('(');
                            q.write(o);
                            o.push(')');
                        }
                    }
                }
            }
        }
    }
    pub fn sql(&self) -> String {
        let mut o = String::new();
        self.write(&mut o);
        o
    }
}

impl Query {
    pub fn of(s: Select) -> Query {
        Query {
            ctes: vec![],
            body: Body::Select(Box::new(s)),
            order: false,
            dirs: 0,
            limit: None,
            offset: None,
        }
    }
    pub fn ncols(&self) -> usize {
        match &self.body {
            Body::Select(s) => s.items.len(),
            Body::SetOp(_, l, _) => l.ncols(),
        }
    }
    pub fn types(&self) -> Vec<Ty> {
        match &self.body {
            Body::Select(s) => s.items.iter().map(Expr::ty).collect(),
            Body::SetOp(_, l, _) => l.types(),
        }
    }
    pub fn sql(&self) -> String {
        let mut o = String::new();
        self.write(&mut o);
        o
    }
    fn write(&self, o: &mut String) {
        if !self.ctes.is_empty() {
            o.push_str(if self.ctes.iter().any(|c| c.rec) {
                "WITH RECURSIVE "
            } else {
                "WITH "
            });
            for (i, c) in self.ctes.iter().enumerate() {
                if i > 0 {
                    o.push_str(", ");
                }
                o.push_str(&c.name);
                o.push_str(match c.mat {
                    None => " AS (",
                    Some(true) => " AS MATERIALIZED (",
                    Some(false) => " AS NOT MATERIALIZED (",
                });
                c.q.write(o);
                o.push_str(") ");
            }
        }
        match &self.body {
            Body::Select(s) => s.write(o, self.order),
            Body::SetOp(op, l, r) => {
                o.push('(');
                l.write(o);
                o.push_str(") ");
                o.push_str(op);
                o.push_str(" (");
                r.write(o);
                o.push(')');
            }
        }
        if self.order {
            o.push_str(" ORDER BY ");
            for i in 0..self.ncols() {
                if i > 0 {
                    o.push_str(", ");
                }
                o.push_str(&(i + 1).to_string());
                let (desc, flip) = (
                    self.dirs >> (2 * i) & 1 == 1,
                    self.dirs >> (2 * i + 1) & 1 == 1,
                );
                if desc {
                    o.push_str(" DESC");
                }
                if flip {
                    o.push_str(if desc { " NULLS LAST" } else { " NULLS FIRST" });
                }
            }
            if let Some(l) = self.limit {
                o.push_str(&format!(" LIMIT {l}"));
            }
            if let Some(off) = self.offset {
                o.push_str(&format!(" OFFSET {off}"));
            }
        }
    }
}

impl Select {
    fn write(&self, o: &mut String, ordered: bool) {
        o.push_str("SELECT ");
        match self.distinct {
            1 => o.push_str("DISTINCT "),
            2 if ordered => o.push_str("DISTINCT ON (1) "),
            _ => {}
        }
        for (i, e) in self.items.iter().enumerate() {
            if i > 0 {
                o.push_str(", ");
            }
            e.write(o);
            o.push_str(&format!(" AS c{i}"));
        }
        o.push_str(" FROM ");
        for (i, f) in self.from.iter().enumerate() {
            if i > 0 {
                o.push_str(", ");
            }
            f.write(o);
        }
        if let Some(w) = &self.filter {
            o.push_str(" WHERE ");
            w.write(o);
        }
        if let Some((kind, keys)) = &self.group {
            let list = |o: &mut String, ks: &[Expr]| {
                for (i, k) in ks.iter().enumerate() {
                    if i > 0 {
                        o.push_str(", ");
                    }
                    k.write(o);
                }
            };
            o.push_str(" GROUP BY ");
            match kind {
                1 | 2 => {
                    o.push_str(if *kind == 1 { "ROLLUP (" } else { "CUBE (" });
                    list(o, keys);
                    o.push(')');
                }
                3 => {
                    o.push_str("GROUPING SETS (");
                    for k in keys {
                        o.push('(');
                        k.write(o);
                        o.push_str("), ");
                    }
                    o.push('(');
                    list(o, keys);
                    o.push_str("), ())");
                }
                _ => list(o, keys),
            }
        }
        if let Some(h) = &self.having {
            o.push_str(" HAVING ");
            h.write(o);
        }
    }
}

impl FromItem {
    fn write(&self, o: &mut String) {
        match self {
            FromItem::Rel(name, alias) => o.push_str(&format!("{name} AS {alias}")),
            FromItem::Sub(q, alias, lateral) => {
                o.push_str(if *lateral { "LATERAL (" } else { "(" });
                q.write(o);
                o.push_str(&format!(") AS {alias}"));
            }
            FromItem::Join(kind, l, r, on) => {
                o.push('(');
                l.write(o);
                o.push_str(&format!(" {kind} "));
                r.write(o);
                match on {
                    Some(e) => {
                        o.push_str(" ON ");
                        e.write(o);
                    }
                    None if *kind != "CROSS JOIN" => o.push_str(" ON true"),
                    None => {}
                }
                o.push(')');
            }
        }
    }
}

// ---------------------------------------------------------------- oracles

impl Query {
    fn select(&self) -> Option<&Select> {
        match &self.body {
            Body::Select(s) if self.ctes.is_empty() && !self.order && s.filter.is_some() => Some(s),
            _ => None,
        }
    }

    /// SQLancer's ternary logic partitioning for a plain select with a WHERE
    /// predicate p: (select without WHERE, the union of the WHERE p, WHERE NOT
    /// p and WHERE p IS NULL selects). The two must give the same multiset.
    pub fn tlp(&self) -> Option<(String, String)> {
        let s = self.select()?;
        let p = s.filter.clone()?;
        let with = |w: Option<Expr>| {
            let mut s = s.clone();
            s.filter = w;
            Query::of(s).sql()
        };
        let parts = [
            with(Some(node!(Bool; "(", p.clone(), ")"))),
            with(Some(node!(Bool; "NOT (", p.clone(), ")"))),
            with(Some(node!(Bool; "((", p, ") IS NULL)"))),
        ];
        Some((with(None), parts.join(" UNION ALL ")))
    }

    /// SQLancer's NoREC: `count(*) WHERE p` must equal the number of rows
    /// for which p, evaluated in the select list, is true.
    pub fn norec(&self) -> Option<(String, String)> {
        let s = self.select()?;
        let p = s.filter.clone()?;
        let mut a = s.clone();
        a.items = vec![Expr::Leaf(Big, "count(*)".into())];
        a.distinct = 0;
        let mut b = a.clone();
        b.filter = None;
        b.items = vec![node!(Big; "coalesce(sum(CASE WHEN ", p, " THEN 1 ELSE 0 END), 0::int8)")];
        Some((Query::of(a).sql(), Query::of(b).sql()))
    }
}

// ---------------------------------------------------------------- reduction

impl Query {
    /// Every one-step simplification of the query: drop a CTE, an output
    /// column, ORDER BY/LIMIT, a set-op branch, a clause, a join side;
    /// replace an expression by a same-typed child or a literal.
    pub fn variants(&self) -> Vec<Query> {
        let mut v = Vec::new();
        let with = |f: &dyn Fn(&mut Query)| {
            let mut q = self.clone();
            f(&mut q);
            q
        };
        for i in 0..self.ctes.len() {
            v.push(with(&|q| {
                q.ctes.remove(i);
            }));
            if self.ctes[i].mat.is_some() {
                v.push(with(&|q| q.ctes[i].mat = None));
            }
        }
        if self.order {
            v.push(with(&|q| {
                q.order = false;
                q.limit = None;
                q.offset = None;
            }));
            if self.limit.is_some() {
                v.push(with(&|q| q.limit = None));
            }
            if self.offset.is_some() {
                v.push(with(&|q| q.offset = None));
            }
            if self.dirs != 0 {
                v.push(with(&|q| q.dirs = 0));
            }
        }
        if self.ncols() > 1 {
            v.extend((0..self.ncols()).filter_map(|i| self.drop_col(i)));
        }
        for i in (0..self.ctes.len()).filter(|&i| !self.ctes[i].rec) {
            for cq in self.ctes[i].q.variants() {
                let mut q = self.clone();
                q.ctes[i].q = cq;
                v.push(q);
            }
        }
        match &self.body {
            Body::SetOp(op, l, r) => {
                v.push(with(&|q| q.body = l.body.clone()));
                v.push(with(&|q| q.body = r.body.clone()));
                if *op != "UNION ALL" {
                    v.push(with(&|q| {
                        q.body = Body::SetOp("UNION ALL", l.clone(), r.clone())
                    }));
                }
                for lv in l.variants() {
                    v.push(with(&|q| {
                        q.body = Body::SetOp(op, Box::new(lv.clone()), r.clone())
                    }));
                }
                for rv in r.variants() {
                    v.push(with(&|q| {
                        q.body = Body::SetOp(op, l.clone(), Box::new(rv.clone()))
                    }));
                }
            }
            Body::Select(s) => {
                for sv in s.variants() {
                    v.push(with(&|q| q.body = Body::Select(Box::new(sv.clone()))));
                }
            }
        }
        v
    }

    fn drop_col(&self, i: usize) -> Option<Query> {
        let mut q = self.clone();
        q.body = match &self.body {
            Body::Select(s) => {
                let mut s = s.clone();
                s.items.remove(i);
                Body::Select(s)
            }
            Body::SetOp(op, l, r) => {
                Body::SetOp(op, Box::new(l.drop_col(i)?), Box::new(r.drop_col(i)?))
            }
        };
        Some(q)
    }
}

impl Select {
    fn variants(&self) -> Vec<Select> {
        let mut v = Vec::new();
        let with = |f: &dyn Fn(&mut Select)| {
            let mut s = self.clone();
            f(&mut s);
            s
        };
        if self.distinct != 0 {
            v.push(with(&|s| s.distinct = 0));
        }
        if self.filter.is_some() {
            v.push(with(&|s| s.filter = None));
        }
        if self.having.is_some() {
            v.push(with(&|s| s.having = None));
        }
        if let Some((kind, keys)) = &self.group {
            v.push(with(&|s| {
                s.group = None;
                s.having = None;
            }));
            if *kind != 0 {
                v.push(with(&|s| s.group = Some((0, keys.clone()))));
            }
            for j in 0..keys.len() {
                let mut ks = keys.clone();
                ks.remove(j);
                if !ks.is_empty() {
                    v.push(with(&|s| s.group = Some((*kind, ks.clone()))));
                }
            }
            for j in 0..keys.len() {
                for kv in keys[j].variants() {
                    let mut ks = keys.clone();
                    ks[j] = kv;
                    v.push(with(&|s| s.group = Some((*kind, ks.clone()))));
                }
            }
        }
        if self.from.len() > 1 {
            for i in 0..self.from.len() {
                v.push(with(&|s| {
                    s.from.remove(i);
                }));
            }
        }
        for i in 0..self.from.len() {
            for fv in self.from[i].variants() {
                v.push(with(&|s| s.from[i] = fv.clone()));
            }
        }
        for i in 0..self.items.len() {
            for ev in self.items[i].variants() {
                v.push(with(&|s| s.items[i] = ev.clone()));
            }
        }
        if let Some(w) = &self.filter {
            for ev in w.variants() {
                v.push(with(&|s| s.filter = Some(ev.clone())));
            }
        }
        if let Some(h) = &self.having {
            for ev in h.variants() {
                v.push(with(&|s| s.having = Some(ev.clone())));
            }
        }
        v
    }
}

impl FromItem {
    fn variants(&self) -> Vec<FromItem> {
        let mut v = Vec::new();
        match self {
            FromItem::Rel(..) => {}
            FromItem::Sub(q, alias, lateral) => {
                if *lateral {
                    v.push(FromItem::Sub(q.clone(), alias.clone(), false));
                }
                for qv in q.variants() {
                    v.push(FromItem::Sub(Box::new(qv), alias.clone(), *lateral));
                }
            }
            FromItem::Join(kind, l, r, on) => {
                v.push((**l).clone());
                v.push((**r).clone());
                if *kind != "JOIN" {
                    v.push(FromItem::Join("JOIN", l.clone(), r.clone(), on.clone()));
                }
                if on.is_some() {
                    v.push(FromItem::Join(kind, l.clone(), r.clone(), None));
                }
                for lv in l.variants() {
                    v.push(FromItem::Join(kind, Box::new(lv), r.clone(), on.clone()));
                }
                for rv in r.variants() {
                    v.push(FromItem::Join(kind, l.clone(), Box::new(rv), on.clone()));
                }
                if let Some(e) = on {
                    for ev in e.variants() {
                        v.push(FromItem::Join(kind, l.clone(), r.clone(), Some(ev)));
                    }
                }
            }
        }
        v
    }
}

impl Expr {
    fn variants(&self) -> Vec<Expr> {
        let Expr::Node(ty, parts) = self else {
            return vec![];
        };
        let mut v = vec![Expr::Leaf(*ty, ty.simple().into())];
        v.extend(parts.iter().filter_map(|p| match p {
            Part::E(e) if e.ty() == *ty => Some(e.clone()),
            _ => None,
        }));
        for (i, p) in parts.iter().enumerate() {
            let mut put = |np: Part| {
                let mut ps = parts.clone();
                ps[i] = np;
                v.push(Expr::Node(*ty, ps));
            };
            match p {
                Part::S(_) => {}
                Part::E(e) => e.variants().into_iter().for_each(|ev| put(Part::E(ev))),
                Part::Q(q) => q.variants().into_iter().for_each(|qv| put(qv.into())),
            }
        }
        v
    }
}

// ---------------------------------------------------------------- generator

#[derive(Clone, Debug)]
struct Col {
    rel: String,
    name: String,
    ty: Ty,
}

impl Col {
    fn expr(&self) -> Expr {
        Expr::Leaf(self.ty, format!("{}.{}", self.rel, self.name))
    }
}

/// What an expression may reference: `local` (this query level's FROM),
/// `outer` (enclosing levels). With `keys` the query is grouped: column
/// leaves come only from the keys, plus aggregates over `local`.
struct Sc<'a> {
    local: &'a [Col],
    outer: &'a [Col],
    keys: Option<&'a [Expr]>,
}

impl Sc<'_> {
    /// Columns a subquery inside this expression may reference.
    fn for_sub(&self) -> Vec<Col> {
        let mut v = self.outer.to_vec();
        if self.keys.is_none() {
            v.extend_from_slice(self.local);
        }
        v
    }
}

#[derive(Clone, Copy)]
struct Cx {
    depth: u32,
    /// Remaining subquery nesting.
    sub: u32,
    /// Window functions allowed (select list of an ungrouped query).
    win: bool,
}

pub struct Gen {
    pub rng: Rng,
    aliases: usize,
    /// CTEs in scope: name, column types.
    ctes: Vec<(String, Vec<Ty>)>,
}

fn cols_of(alias: &str, tys: &[Ty]) -> Vec<Col> {
    tys.iter()
        .enumerate()
        .map(|(i, t)| Col {
            rel: alias.into(),
            name: format!("c{i}"),
            ty: *t,
        })
        .collect()
}

impl Gen {
    pub fn new(seed: u64) -> Gen {
        Gen {
            rng: Rng::new(seed),
            aliases: 0,
            ctes: vec![],
        }
    }

    fn alias(&mut self, p: &str) -> String {
        self.aliases += 1;
        format!("{p}{}", self.aliases)
    }

    /// A top-level query for the differential oracle.
    pub fn query(&mut self) -> Query {
        self.ctes.clear();
        let mut ctes = Vec::new();
        if self.rng.chance(25) {
            for i in 0..1 + self.rng.below(2) {
                let name = format!("w{i}");
                let (q, rec) = if self.rng.chance(25) {
                    (self.recursive(&name), true)
                } else {
                    (self.query_at(None, &[], 1, false), false)
                };
                self.ctes.push((name.clone(), q.types()));
                let mat = match self.rng.below(3) {
                    0 => None,
                    1 => Some(true),
                    _ => Some(false),
                };
                ctes.push(Cte { name, mat, rec, q });
            }
        }
        let mut q = self.query_at(None, &[], 2, true);
        q.ctes = ctes;
        q
    }

    /// `SELECT a FROM t WHERE ..  UNION [ALL] SELECT c0 + 1 FROM name WHERE c0 < k`:
    /// always terminates, one int column.
    fn recursive(&mut self, name: &str) -> Query {
        let sel = |items: Vec<Expr>, rel: &str, filter: String| {
            Query::of(Select {
                distinct: 0,
                items,
                from: vec![FromItem::Rel(rel.into(), "r".into())],
                filter: Some(Expr::Leaf(Bool, filter)),
                group: None,
                having: None,
            })
        };
        let t = self.rng.pick(&["t1", "t2", "t3", "t4", "e", "p"]);
        let (lo, k) = (self.rng.below(3), 1 + self.rng.below(7));
        let base = sel(
            vec![Expr::Leaf(Int, "r.a".into())],
            t,
            format!("r.a BETWEEN {lo} AND {}", lo + 2),
        );
        let step = sel(
            vec![Expr::Leaf(Int, "r.c0 + 1".into())],
            name,
            format!("r.c0 < {k}"),
        );
        let op = self.rng.pick(&["UNION", "UNION ALL"]);
        Query {
            body: Body::SetOp(op, Box::new(base.clone()), Box::new(step)),
            ..base
        }
    }

    /// A plain select with a WHERE predicate, for TLP and NoREC.
    pub fn oracle_query(&mut self) -> Query {
        self.ctes.clear();
        let (from, local) = self.from(&[], 1);
        let sc = Sc {
            local: &local,
            outer: &[],
            keys: None,
        };
        let cx = Cx {
            depth: 2,
            sub: 1,
            win: false,
        };
        let items = (0..1 + self.rng.below(3))
            .map(|_| {
                let t = self.rng.pick(&TYS);
                self.expr(t, &sc, cx)
            })
            .collect();
        let filter = Some(self.expr(Bool, &sc, Cx { depth: 3, ..cx }));
        Query::of(Select {
            distinct: 0,
            items,
            from,
            filter,
            group: None,
            having: None,
        })
    }

    fn query_at(&mut self, want: Option<&[Ty]>, outer: &[Col], sub: u32, top: bool) -> Query {
        let body = if sub > 0 && self.rng.chance(12) {
            let l = self.query_at(want, outer, sub - 1, false);
            let tys = l.types();
            let r = self.query_at(Some(&tys), outer, sub - 1, false);
            let op = self.rng.pick(&[
                "UNION",
                "UNION ALL",
                "INTERSECT",
                "INTERSECT ALL",
                "EXCEPT",
                "EXCEPT ALL",
            ]);
            Body::SetOp(op, Box::new(l), Box::new(r))
        } else {
            Body::Select(Box::new(self.select(want, outer, sub, top)))
        };
        let mut q = Query {
            ctes: vec![],
            body,
            order: false,
            dirs: self.rng.next_u64(),
            limit: None,
            offset: None,
        };
        if self.rng.chance(if top { 50 } else { 15 }) {
            q.order = true;
            if self.rng.chance(50) {
                q.limit = Some(self.rng.below(12) as u32);
            }
            if self.rng.chance(25) {
                q.offset = Some(self.rng.below(5) as u32);
            }
        }
        q
    }

    fn select(&mut self, want: Option<&[Ty]>, outer: &[Col], sub: u32, top: bool) -> Select {
        let (from, local) = self.from(outer, sub);
        let sc = Sc {
            local: &local,
            outer,
            keys: None,
        };
        let tys: Vec<Ty> = match want {
            Some(w) => w.to_vec(),
            None => (0..1 + self.rng.below(3))
                .map(|_| self.rng.pick(&TYS))
                .collect(),
        };
        let filter = self.rng.chance(60).then(|| {
            self.expr(
                Bool,
                &sc,
                Cx {
                    depth: 3,
                    sub,
                    win: false,
                },
            )
        });
        let mut s = Select {
            distinct: 0,
            items: vec![],
            from,
            filter,
            group: None,
            having: None,
        };
        if self.rng.chance(25) {
            let keys: Vec<Expr> = (0..self.rng.below(3)).map(|_| self.key(&local)).collect();
            let gs = Sc {
                local: &local,
                outer,
                keys: Some(&keys),
            };
            let cx = Cx {
                depth: 2,
                sub,
                win: false,
            };
            s.items = tys.iter().map(|t| self.expr(*t, &gs, cx)).collect();
            if self.rng.chance(30) {
                s.having = Some(self.expr(Bool, &gs, cx));
            }
            if !keys.is_empty() {
                let kind = if self.rng.chance(60) {
                    0
                } else {
                    1 + self.rng.below(3) as u8
                };
                s.group = Some((kind, keys));
            }
        } else {
            let cx = Cx {
                depth: 2,
                sub,
                win: self.rng.chance(30),
            };
            s.items = tys.iter().map(|t| self.expr(*t, &sc, cx)).collect();
            if self.rng.chance(15) {
                s.distinct = if top && self.rng.chance(40) { 2 } else { 1 };
            }
        }
        s
    }

    /// A GROUP BY key: a column, or an expression that isn't a bare literal
    /// (an integer constant would mean an output column position).
    fn key(&mut self, local: &[Col]) -> Expr {
        if self.rng.chance(70) {
            return self.rng.pick(local).expr();
        }
        let sc = Sc {
            local,
            outer: &[],
            keys: None,
        };
        let t = self.rng.pick(&TYS);
        self.typed(
            t,
            &sc,
            Cx {
                depth: 0,
                sub: 0,
                win: false,
            },
        )
    }

    /// FROM list (usually one join tree) and the columns it provides.
    fn from(&mut self, outer: &[Col], sub: u32) -> (Vec<FromItem>, Vec<Col>) {
        let (mut froms, mut cols) = (Vec::new(), Vec::new());
        for _ in 0..if self.rng.chance(15) { 2 } else { 1 } {
            let (mut f, mut fc) = self.rel_item(outer, sub);
            // fewer joins below the top level keeps queries cheap
            let joins = match self.rng.below(10) {
                0..=3 => 0,
                4..=7 => 1,
                _ if sub >= 2 => 2,
                _ => 0,
            };
            for _ in 0..joins {
                let mut kind = self.rng.pick(&[
                    "JOIN",
                    "LEFT JOIN",
                    "RIGHT JOIN",
                    "FULL JOIN",
                    "CROSS JOIN",
                    "LEFT JOIN",
                    "JOIN",
                ]);
                let lateral =
                    sub > 0 && kind != "RIGHT JOIN" && kind != "FULL JOIN" && self.rng.chance(20);
                let (r, rc) = if lateral {
                    let mut lo = fc.clone();
                    lo.extend_from_slice(outer);
                    self.sub_item(&lo, sub - 1, true)
                } else {
                    self.rel_item(outer, sub)
                };
                let pairs: Vec<(Col, Col)> = fc
                    .iter()
                    .flat_map(|a| {
                        rc.iter()
                            .filter(|b| b.ty == a.ty)
                            .map(|b| (a.clone(), b.clone()))
                    })
                    .collect();
                if kind == "FULL JOIN" && pairs.is_empty() {
                    kind = "LEFT JOIN";
                }
                let eq = |g: &mut Gen| {
                    let (a, b) = g.rng.pick(&pairs);
                    node!(Bool; "(", a.expr(), " = ", b.expr(), ")")
                };
                let on = if kind == "CROSS JOIN" {
                    None
                } else if kind == "FULL JOIN" {
                    let mut e = eq(self);
                    if self.rng.chance(30) {
                        e = node!(Bool; "(", e, " AND ", eq(self), ")");
                    }
                    Some(e)
                } else {
                    let mut all = fc.clone();
                    all.extend_from_slice(&rc);
                    let sc = Sc {
                        local: &all,
                        outer,
                        keys: None,
                    };
                    let cx = Cx {
                        depth: 2,
                        sub,
                        win: false,
                    };
                    let r = self.rng.below(4);
                    Some(if pairs.is_empty() || r == 0 {
                        self.expr(Bool, &sc, cx)
                    } else if r == 1 {
                        let e = eq(self);
                        node!(Bool; "(", e, " AND ", self.expr(Bool, &sc, cx), ")")
                    } else {
                        eq(self)
                    })
                };
                f = FromItem::Join(kind, Box::new(f), Box::new(r), on);
                fc.extend(rc);
            }
            froms.push(f);
            cols.extend(fc);
        }
        (froms, cols)
    }

    fn rel_item(&mut self, outer: &[Col], sub: u32) -> (FromItem, Vec<Col>) {
        if sub > 0 && self.rng.chance(20) {
            return self.sub_item(outer, sub - 1, false);
        }
        let alias = self.alias("x");
        let n = TABLES.len() + self.ctes.len();
        let i = self.rng.below(n + 2) % n; // a little extra weight on t1, t2
        if i < TABLES.len() {
            let cols = COLS
                .iter()
                .map(|(c, t)| Col {
                    rel: alias.clone(),
                    name: (*c).into(),
                    ty: *t,
                })
                .collect();
            (FromItem::Rel(TABLES[i].0.into(), alias), cols)
        } else {
            let (name, tys) = self.ctes[i - TABLES.len()].clone();
            let cols = cols_of(&alias, &tys);
            (FromItem::Rel(name, alias), cols)
        }
    }

    fn sub_item(&mut self, outer: &[Col], sub: u32, lateral: bool) -> (FromItem, Vec<Col>) {
        let q = self.query_at(None, outer, sub, false);
        let alias = self.alias("q");
        let cols = cols_of(&alias, &q.types());
        (FromItem::Sub(Box::new(q), alias, lateral), cols)
    }

    fn lit(&mut self, ty: Ty) -> Expr {
        if self.rng.chance(8) {
            let name = match ty {
                Int => "int4",
                Big => "int8",
                Num => "numeric",
                Text => "text",
                Bool => "bool",
                Date => "date",
                Ts => "timestamp",
            };
            return Expr::Leaf(ty, format!("NULL::{name}"));
        }
        let s = match ty {
            Int => self
                .rng
                .pick(&["0", "1", "2", "3", "5", "7", "10", "42", "(-1)", "(-3)"])
                .into(),
            Big => self
                .rng
                .pick(&[
                    "0::int8",
                    "1::int8",
                    "42::int8",
                    "10000000000",
                    "(-5000000000)",
                ])
                .into(),
            Num => self
                .rng
                .pick(&["0.00", "1.50", "(-2.25)", "10.00", "3.75", "0.25"])
                .into(),
            Text => self.rng.pick(&TEXTS).into(),
            Bool => self.rng.pick(&["true", "false"]).into(),
            Date => format!("DATE '{}'", self.rng.pick(&DATES)),
            Ts => format!(
                "TIMESTAMP '{} {}'",
                self.rng.pick(&DATES),
                self.rng.pick(&TIMES)
            ),
        };
        Expr::Leaf(ty, s)
    }

    fn leaf(&mut self, ty: Ty, sc: &Sc, cx: Cx) -> Expr {
        if let Some(keys) = sc.keys {
            let ks: Vec<&Expr> = keys.iter().filter(|k| k.ty() == ty).collect();
            let r = self.rng.below(10);
            if r < 5 && !ks.is_empty() {
                return self.rng.pick(&ks).clone();
            }
            if r == 5 && ty == Int && !keys.is_empty() {
                let k = self.rng.pick(keys);
                return node!(Int; "GROUPING(", k, ")");
            }
            if r < 9 {
                return self.agg(ty, sc.local);
            }
            return self.lit(ty);
        }
        if cx.win && self.rng.chance(20) {
            return self.window(ty, sc.local);
        }
        let cols: Vec<&Col> = sc
            .local
            .iter()
            .chain(sc.outer)
            .filter(|c| c.ty == ty)
            .collect();
        if !cols.is_empty() && self.rng.chance(75) {
            return self.rng.pick(&cols).expr();
        }
        self.lit(ty)
    }

    fn expr(&mut self, ty: Ty, sc: &Sc, cx: Cx) -> Expr {
        if cx.depth == 0 || self.rng.chance(25) {
            return self.leaf(ty, sc, cx);
        }
        let c = Cx {
            depth: cx.depth - 1,
            ..cx
        };
        match self.rng.below(20) {
            0 | 1 => {
                let p = self.expr(Bool, sc, c);
                let a = self.expr(ty, sc, c);
                let b = self.expr(ty, sc, c);
                node!(ty; "CASE WHEN ", p, " THEN ", a, " ELSE ", b, " END")
            }
            2 => {
                let a = self.expr(ty, sc, c);
                let b = self.expr(ty, sc, c);
                node!(ty; "COALESCE(", a, ", ", b, ")")
            }
            3 => {
                let a = self.expr(ty, sc, c);
                let b = self.expr(ty, sc, c);
                node!(ty; "NULLIF(", a, ", ", b, ")")
            }
            4 | 5 if cx.sub > 0 => self.scalar_sub(ty, sc, cx.sub - 1),
            _ => self.typed(ty, sc, c),
        }
    }

    /// Type-specific operators and functions; never a bare leaf.
    fn typed(&mut self, ty: Ty, sc: &Sc, c: Cx) -> Expr {
        let e = |g: &mut Gen, t| g.expr(t, sc, c);
        match ty {
            Int => match self.rng.below(8) {
                0 => node!(Int; "(", e(self, Int), " + ", e(self, Int), ")"),
                1 => node!(Int; "(", e(self, Int), " - ", e(self, Int), ")"),
                2 => {
                    let k = self.rng.pick(&["2", "3", "10", "(-1)"]);
                    node!(Int; "(", e(self, Int), " * ", k, ")")
                }
                3 => {
                    let k = self.rng.pick(&["2", "3", "7"]);
                    node!(Int; "(", e(self, Int), " % ", k, ")")
                }
                4 => node!(Int; "abs(", e(self, Int), ")"),
                5 => node!(Int; "length(", e(self, Text), ")"),
                6 => node!(Int; "(", e(self, Date), " - ", e(self, Date), ")"),
                _ if self.rng.chance(50) => node!(Int; "(", e(self, Bool), ")::int4"),
                _ => node!(Int; "(", self.leaf(Num, sc, c), ")::int4"),
            },
            Big => match self.rng.below(5) {
                0 => node!(Big; "(", e(self, Big), " + ", e(self, Big), ")"),
                1 => node!(Big; "(", e(self, Big), " - ", e(self, Big), ")"),
                2 => node!(Big; "(", e(self, Int), ")::int8"),
                3 => {
                    let k = self.rng.pick(&["2", "3", "(-1)"]);
                    node!(Big; "(", e(self, Big), " * ", k, ")")
                }
                _ => node!(Big; "abs(", e(self, Big), ")"),
            },
            Num => match self.rng.below(6) {
                0 => node!(Num; "(", e(self, Num), " + ", e(self, Num), ")"),
                1 => node!(Num; "(", e(self, Num), " - ", e(self, Num), ")"),
                2 => node!(Num; "round((", e(self, Num), " * ", e(self, Num), "), 2)"),
                3 => node!(Num; "(", e(self, Int), ")::numeric(12,2)"),
                4 => node!(Num; "round((", e(self, Num), " / NULLIF(", e(self, Num), ", 0)), 2)"),
                _ => node!(Num; "abs(", e(self, Num), ")"),
            },
            Text => match self.rng.below(9) {
                0 => node!(Text; "(", e(self, Text), " || ", e(self, Text), ")"),
                1 => node!(Text; "upper(", e(self, Text), ")"),
                2 => node!(Text; "lower(", e(self, Text), ")"),
                3 => node!(Text; "substr(", e(self, Text), ", 1, 2)"),
                4 => node!(Text; "(", e(self, Int), ")::text"),
                5 => node!(Text; "(", e(self, Date), ")::text"),
                6 => node!(Text; "replace(", e(self, Text), ", 'a', 'x')"),
                7 => node!(Text; "(", e(self, Num), ")::text"),
                _ => node!(Text; "left(", e(self, Text), ", 1)"),
            },
            Date => match self.rng.below(5) {
                0 => {
                    let k = self.rng.pick(&["1", "7", "30", "365"]);
                    node!(Date; "(", e(self, Date), " + ", k, ")")
                }
                1 => node!(Date; "(", e(self, Date), " - 1)"),
                2 => node!(Date; "(", e(self, Ts), ")::date"),
                3 => node!(Date; "greatest(", e(self, Date), ", ", e(self, Date), ")"),
                _ => node!(Date; "least(", e(self, Date), ", ", e(self, Date), ")"),
            },
            Ts => match self.rng.below(5) {
                0 => node!(Ts; "(", e(self, Ts), " + INTERVAL '1 day')"),
                1 => node!(Ts; "(", e(self, Ts), " - INTERVAL '90 minutes')"),
                2 => node!(Ts; "(", e(self, Date), ")::timestamp"),
                3 => node!(Ts; "date_trunc('month', ", e(self, Ts), ")"),
                _ => node!(Ts; "greatest(", e(self, Ts), ", ", e(self, Ts), ")"),
            },
            Bool => self.pred(sc, c),
        }
    }

    fn pred(&mut self, sc: &Sc, c: Cx) -> Expr {
        let e = |g: &mut Gen, t| g.expr(t, sc, c);
        let any_ty = |g: &mut Gen| g.rng.pick(&[Int, Int, Big, Num, Text, Text, Date, Ts]);
        match self.rng.below(18) {
            4 => {
                let t = self.rng.pick(&TYS);
                let op = self.rng.pick(&[" IS NULL", " IS NOT NULL"]);
                node!(Bool; "(", e(self, t), op, ")")
            }
            5 => node!(Bool; "(NOT ", e(self, Bool), ")"),
            6 => node!(Bool; "(", e(self, Bool), " AND ", e(self, Bool), ")"),
            7 => node!(Bool; "(", e(self, Bool), " OR ", e(self, Bool), ")"),
            8 => {
                let t = any_ty(self);
                let op = self
                    .rng
                    .pick(&[" BETWEEN ", " NOT BETWEEN ", " BETWEEN SYMMETRIC "]);
                node!(Bool; "(", e(self, t), op, e(self, t), " AND ", e(self, t), ")")
            }
            9 => {
                let t = any_ty(self);
                let op = self.rng.pick(&[" IN (", " NOT IN ("]);
                let (a, b, l3) = (self.lit(t), self.lit(t), self.lit(t));
                node!(Bool; "(", e(self, t), op, a, ", ", b, ", ", l3, "))")
            }
            10 => {
                let op = self.rng.pick(&[" LIKE ", " NOT LIKE "]);
                let pat = self
                    .rng
                    .pick(&["'a%'", "'%b'", "'_'", "'%'", "'a_c'", "''"]);
                node!(Bool; "(", e(self, Text), op, pat, ")")
            }
            11 => {
                let op = self.rng.pick(&[
                    " IS TRUE",
                    " IS NOT TRUE",
                    " IS FALSE",
                    " IS NOT FALSE",
                    " IS UNKNOWN",
                ]);
                node!(Bool; "(", e(self, Bool), op, ")")
            }
            12 | 13 if c.sub > 0 => {
                let outer = sc.for_sub();
                let q = self.query_at(None, &outer, c.sub - 1, false);
                let op = self.rng.pick(&["EXISTS ", "NOT EXISTS "]);
                node!(Bool; "(", op, q, ")")
            }
            14 | 15 if c.sub > 0 => {
                let t = any_ty(self);
                let outer = sc.for_sub();
                let q = self.query_at(Some(&[t]), &outer, c.sub - 1, false);
                let op = self.rng.pick(&[" IN ", " NOT IN "]);
                node!(Bool; "(", e(self, t), op, q, ")")
            }
            16 if c.sub > 0 => {
                let t = any_ty(self);
                let outer = sc.for_sub();
                let q = self.query_at(Some(&[t]), &outer, c.sub - 1, false);
                let op = self
                    .rng
                    .pick(&[" = ANY ", " < ANY ", " <> ALL ", " >= ALL ", " > ANY "]);
                node!(Bool; "(", e(self, t), op, q, ")")
            }
            _ => {
                let t = any_ty(self);
                let a = e(self, t);
                // mixed-type comparisons now and then
                let bt = match t {
                    Int if self.rng.chance(30) => self.rng.pick(&[Big, Num]),
                    t => t,
                };
                let op = self.rng.pick(&[
                    " = ",
                    " <> ",
                    " < ",
                    " <= ",
                    " > ",
                    " >= ",
                    " IS DISTINCT FROM ",
                    " IS NOT DISTINCT FROM ",
                ]);
                node!(Bool; "(", a, op, e(self, bt), ")")
            }
        }
    }

    /// A scalar subquery: an aggregate (exactly one row), or one column
    /// under ORDER BY 1 LIMIT 1.
    fn scalar_sub(&mut self, ty: Ty, sc: &Sc, sub: u32) -> Expr {
        let outer = sc.for_sub();
        let (from, local) = self.from(&outer, sub);
        let inner = Sc {
            local: &local,
            outer: &outer,
            keys: None,
        };
        let cx = Cx {
            depth: 1,
            sub: 0,
            win: false,
        };
        let filter = self.rng.chance(60).then(|| {
            self.expr(
                Bool,
                &inner,
                Cx {
                    depth: 2,
                    sub,
                    win: false,
                },
            )
        });
        let agg = self.rng.chance(60);
        let item = if agg {
            let gs = Sc {
                local: &local,
                outer: &outer,
                keys: Some(&[]),
            };
            self.expr(ty, &gs, cx)
        } else {
            self.expr(ty, &inner, cx)
        };
        let mut q = Query::of(Select {
            distinct: 0,
            items: vec![item],
            from,
            filter,
            group: None,
            having: None,
        });
        // Also under an aggregate: the item may turn out to have none.
        q.order = true;
        q.dirs = self.rng.next_u64();
        q.limit = Some(1);
        node!(ty; q)
    }

    /// `name(args) [FILTER (WHERE p)]` with arguments over `local` only (an
    /// outer column would make it the outer query's aggregate).
    fn agg(&mut self, ty: Ty, local: &[Col]) -> Expr {
        let sc = Sc {
            local,
            outer: &[],
            keys: None,
        };
        let cx = Cx {
            depth: 1,
            sub: 0,
            win: false,
        };
        let a = |g: &mut Gen, t| g.expr(t, &sc, cx);
        let mm = self.rng.pick(&["min(", "max("]);
        let call: Vec<Part> = match ty {
            Int | Date | Ts => vec![mm.into(), a(self, ty).into(), ")".into()],
            Big => match self.rng.below(5) {
                0 => vec!["count(*)".into()],
                1 => {
                    let t = self.rng.pick(&TYS);
                    vec!["count(".into(), a(self, t).into(), ")".into()]
                }
                2 => {
                    let t = self.rng.pick(&TYS);
                    vec!["count(DISTINCT ".into(), a(self, t).into(), ")".into()]
                }
                3 => vec!["sum(".into(), a(self, Int).into(), ")".into()],
                _ => vec![mm.into(), a(self, Big).into(), ")".into()],
            },
            Num => match self.rng.below(4) {
                0 => vec!["sum(".into(), a(self, Num).into(), ")".into()],
                1 => vec!["sum(DISTINCT ".into(), a(self, Num).into(), ")".into()],
                2 => {
                    let t = self.rng.pick(&[Int, Num]);
                    vec!["avg(".into(), a(self, t).into(), ")".into()]
                }
                _ => vec![mm.into(), a(self, Num).into(), ")".into()],
            },
            Text => {
                if self.rng.chance(30) {
                    let x = a(self, Text);
                    vec![
                        "string_agg(".into(),
                        x.clone().into(),
                        ", ',' ORDER BY ".into(),
                        x.into(),
                        ")".into(),
                    ]
                } else {
                    vec![mm.into(), a(self, Text).into(), ")".into()]
                }
            }
            Bool => {
                let f = self.rng.pick(&["bool_and(", "bool_or(", "every("]);
                vec![f.into(), a(self, Bool).into(), ")".into()]
            }
        };
        let mut call = call;
        if self.rng.chance(20) {
            call.extend([" FILTER (WHERE ".into(), a(self, Bool).into(), ")".into()]);
        }
        let is_avg = matches!(&call[0], Part::S(s) if s == "avg(");
        let e = Expr::Node(ty, call);
        if is_avg {
            node!(Num; "round(", e, ", 2)")
        } else {
            e
        }
    }

    /// A window function whose result doesn't depend on the order of peers.
    fn window(&mut self, ty: Ty, local: &[Col]) -> Expr {
        let sc = Sc {
            local,
            outer: &[],
            keys: None,
        };
        let cx = Cx {
            depth: 1,
            sub: 0,
            win: false,
        };
        let a = |g: &mut Gen, t| g.expr(t, &sc, cx);
        if self.rng.chance(25) {
            // ORDER BY every column: peers are identical rows, so results are deterministic.
            let all: Vec<String> = local
                .iter()
                .map(|c| format!("{}.{}", c.rel, c.name))
                .collect();
            let order = format!(" OVER (ORDER BY {})", all.join(", "));
            let k = 1 + self.rng.below(3);
            let mut parts: Vec<Part> = if ty == Int && self.rng.chance(40) {
                vec![format!("ntile({})", 1 + self.rng.below(5)).into()]
            } else {
                let f = self.rng.pick(&["lag(", "lead("]);
                vec![f.into(), a(self, ty).into(), format!(", {k})").into()]
            };
            parts.push(order.into());
            return Expr::Node(ty, parts);
        }
        let mm = self.rng.pick(&["min(", "max("]);
        let mut parts: Vec<Part> = match ty {
            Big => match self.rng.below(5) {
                0 => vec!["rank()".into()],
                1 => vec!["dense_rank()".into()],
                2 => vec!["count(*)".into()],
                3 => {
                    let t = self.rng.pick(&TYS);
                    vec!["count(".into(), a(self, t).into(), ")".into()]
                }
                _ => vec!["sum(".into(), a(self, Int).into(), ")".into()],
            },
            Num if self.rng.chance(50) => vec!["sum(".into(), a(self, Num).into(), ")".into()],
            Bool => vec!["bool_or(".into(), a(self, Bool).into(), ")".into()],
            _ => vec![mm.into(), a(self, ty).into(), ")".into()],
        };
        parts.push(" OVER (".into());
        if self.rng.chance(60) {
            let t = self.rng.pick(&TYS);
            parts.extend(["PARTITION BY ".into(), a(self, t).into()]);
        }
        if self.rng.chance(70) {
            let t = self.rng.pick(&TYS);
            let dir = self.rng.pick(&["", " DESC", " NULLS FIRST"]);
            parts.extend([" ORDER BY ".into(), a(self, t).into(), dir.into()]);
            let frame = self.rng.pick(&[
                "",
                "",
                " RANGE BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING",
                " ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING",
            ]);
            parts.push(frame.into());
        }
        parts.push(")".into());
        Expr::Node(ty, parts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parses(sql: &str) {
        let mut notices = Vec::new();
        if let Err(e) = parser::raw_parser(sql, Default::default(), &mut notices) {
            panic!("{sql}\n{e:?}");
        }
    }

    #[test]
    fn deterministic_and_parses() {
        let mut all = String::new();
        for seed in 0..300 {
            let q = Gen::new(seed).query().sql();
            assert_eq!(q, Gen::new(seed).query().sql());
            parses(&q);
            all += &q;
            let o = Gen::new(seed).oracle_query();
            let (a, b) = o.tlp().unwrap();
            parses(&a);
            parses(&b);
            let (a, b) = o.norec().unwrap();
            parses(&a);
            parses(&b);
        }
        for f in ["WITH RECURSIVE", "ntile(", "lag(", "lead("] {
            assert!(all.contains(f), "generator never emits {f}");
        }
        parses(&schema_sql());
    }

    #[test]
    fn variants_parse() {
        let q = Gen::new(7).query();
        let v = q.variants();
        assert!(!v.is_empty());
        for x in v.iter().take(200) {
            parses(&x.sql());
        }
    }
}
