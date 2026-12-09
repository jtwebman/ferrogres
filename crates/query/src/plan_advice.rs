//! contrib/pg_plan_advice: the plan advice mini-language (pgpa_scanner.l,
//! pgpa_parser.y, pgpa_ast.c), the trove of supplied advice with its
//! EXPLAIN feedback (pgpa_trove.c, pg_plan_advice.c), and advice generated
//! from a finished plan (pgpa_walker.c, pgpa_output.c).
//!
//! ponytail: advice is reported, not enforced: the planner doesn't consult
//! it, and an entry counts as matched when the plan has its relations
//! (stock's planner sets the flag where it applies the advice); a matched
//! entry the generated advice doesn't repeat is "failed".

use crate::nodes::Plan;

/// `pgpa_advice_tag_type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    BitmapHeapScan,
    DoNotScan,
    ForeignJoin,
    Gather,
    GatherMerge,
    HashJoin,
    IndexOnlyScan,
    IndexScan,
    JoinOrder,
    MergeJoinMaterialize,
    MergeJoinPlain,
    NestedLoopMaterialize,
    NestedLoopMemoize,
    NestedLoopPlain,
    NoGather,
    Partitionwise,
    SemijoinNonUnique,
    SemijoinUnique,
    SeqScan,
    TidScan,
}

const TAGS: &[(&str, Tag)] = &[
    ("BITMAP_HEAP_SCAN", Tag::BitmapHeapScan),
    ("DO_NOT_SCAN", Tag::DoNotScan),
    ("FOREIGN_JOIN", Tag::ForeignJoin),
    ("GATHER", Tag::Gather),
    ("GATHER_MERGE", Tag::GatherMerge),
    ("HASH_JOIN", Tag::HashJoin),
    ("INDEX_ONLY_SCAN", Tag::IndexOnlyScan),
    ("INDEX_SCAN", Tag::IndexScan),
    ("JOIN_ORDER", Tag::JoinOrder),
    ("MERGE_JOIN_MATERIALIZE", Tag::MergeJoinMaterialize),
    ("MERGE_JOIN_PLAIN", Tag::MergeJoinPlain),
    ("NESTED_LOOP_MATERIALIZE", Tag::NestedLoopMaterialize),
    ("NESTED_LOOP_MEMOIZE", Tag::NestedLoopMemoize),
    ("NESTED_LOOP_PLAIN", Tag::NestedLoopPlain),
    ("NO_GATHER", Tag::NoGather),
    ("PARTITIONWISE", Tag::Partitionwise),
    ("SEMIJOIN_NON_UNIQUE", Tag::SemijoinNonUnique),
    ("SEMIJOIN_UNIQUE", Tag::SemijoinUnique),
    ("SEQ_SCAN", Tag::SeqScan),
    ("TID_SCAN", Tag::TidScan),
];

impl Tag {
    /// `pgpa_cstring_advice_tag`.
    pub fn name(self) -> &'static str {
        TAGS.iter().find(|t| t.1 == self).unwrap().0
    }

    /// `pgpa_parse_advice_tag` (of a downcased name).
    fn parse(s: &str) -> Option<Tag> {
        TAGS.iter()
            .find(|t| t.0.eq_ignore_ascii_case(s))
            .map(|t| t.1)
    }

    fn is_scan(self) -> bool {
        use Tag::*;
        matches!(
            self,
            BitmapHeapScan | DoNotScan | IndexOnlyScan | IndexScan | SeqScan | TidScan
        )
    }

    fn is_rel(self) -> bool {
        matches!(
            self,
            Tag::Partitionwise | Tag::Gather | Tag::GatherMerge | Tag::NoGather
        )
    }
}

/// `pgpa_identifier`: alias#occurrence/partnsp.partrel@plan_name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rid {
    pub alias: String,
    pub occurrence: i32,
    pub part: Option<(String, String)>,
    pub plan: Option<String>,
}

impl std::fmt::Display for Rid {
    /// `pgpa_identifier_string`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let q = |s: &str| guc::quote_identifier(s, false);
        write!(f, "{}", q(&self.alias))?;
        if self.occurrence > 1 {
            write!(f, "#{}", self.occurrence)?;
        }
        if let Some((n, r)) = &self.part {
            write!(f, "/{}.{}", q(n), q(r))?;
        }
        if let Some(p) = &self.plan {
            write!(f, "@{}", q(p))?;
        }
        Ok(())
    }
}

/// An index target: optional schema, name.
pub type IndexName = (Option<String>, String);

/// `pgpa_advice_target`.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A relation, with an index (`pgpa_index_target`: schema, name) for
    /// INDEX_SCAN and INDEX_ONLY_SCAN.
    Id(Rid, Option<IndexName>),
    Ordered(Vec<Target>),
    Unordered(Vec<Target>),
}

impl std::fmt::Display for Target {
    /// `pgpa_format_advice_target` (+ `pgpa_format_index_target`).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (open, close, kids) = match self {
            Target::Id(r, idx) => {
                write!(f, "{r}")?;
                if let Some((nsp, name)) = idx {
                    f.write_str(" ")?;
                    if let Some(n) = nsp {
                        write!(f, "{}.", guc::quote_identifier(n, false))?;
                    }
                    f.write_str(&guc::quote_identifier(name, false))?;
                }
                return Ok(());
            }
            Target::Ordered(k) => ('(', ')', k),
            Target::Unordered(k) => ('{', '}', k),
        };
        write!(f, "{open}")?;
        for (i, k) in kids.iter().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            write!(f, "{k}")?;
        }
        write!(f, "{close}")
    }
}

impl Target {
    fn rids<'a>(&'a self, out: &mut Vec<&'a Rid>) {
        match self {
            Target::Id(r, _) => out.push(r),
            Target::Ordered(k) | Target::Unordered(k) => k.iter().for_each(|k| k.rids(out)),
        }
    }
}

/// `pgpa_advice_item`.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub tag: Tag,
    pub targets: Vec<Target>,
}

// --- scanner (pgpa_scanner.l) ---

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    /// A tag keyword (also usable as an identifier).
    Tag(Tag, String),
    Int(i32),
    Char(u8),
    Eof,
}

struct Parser<'s> {
    s: &'s [u8],
    i: usize,
    /// The text of the token scanned last (flex's `yytext`).
    text: String,
    /// The first error (`pgpa_yyerror` reports only the first one).
    err: Option<String>,
    peeked: Option<Tok>,
}

fn ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c >= 0x80
}

fn ident_cont(c: u8) -> bool {
    ident_start(c) || c.is_ascii_digit() || c == b'$'
}

impl Parser<'_> {
    /// `pgpa_yyerror`.
    fn error(&mut self, msg: &str) {
        if self.err.is_none() {
            self.err = Some(if self.text.is_empty() {
                format!("{msg} at end of input")
            } else {
                format!("{msg} at or near \"{}\"", self.text)
            });
        }
    }

    fn lex(&mut self) -> Tok {
        let s = self.s;
        loop {
            while self.i < s.len() && b" \t\n\r\x0c\x0b".contains(&s[self.i]) {
                self.i += 1;
            }
            let st = self.i;
            let Some(&c) = s.get(st) else {
                self.text.clear();
                return Tok::Eof;
            };
            let text = |a: usize, b: usize| String::from_utf8_lossy(&s[a..b]).into_owned();
            if s[st..].starts_with(b"/*") {
                // xc: no nesting
                match s[st + 2..].windows(2).position(|w| w == b"*/") {
                    Some(p) => {
                        self.i = st + 2 + p + 2;
                        continue;
                    }
                    None => {
                        self.i = s.len();
                        self.text.clear();
                        self.error("unterminated comment");
                        continue;
                    }
                }
            }
            if c == b'"' {
                let mut j = st + 1;
                let mut lit = Vec::new();
                loop {
                    match s.get(j) {
                        None => {
                            self.i = s.len();
                            self.text.clear();
                            self.error("unterminated quoted identifier");
                            return Tok::Eof;
                        }
                        Some(b'"') if s.get(j + 1) == Some(&b'"') => {
                            lit.push(b'"');
                            j += 2;
                        }
                        Some(b'"') => break,
                        Some(&b) => {
                            lit.push(b);
                            j += 1;
                        }
                    }
                }
                self.i = j + 1;
                self.text = "\"".into();
                if lit.is_empty() {
                    self.error("zero-length delimited identifier");
                }
                return Tok::Ident(String::from_utf8_lossy(&lit).into_owned());
            }
            if ident_start(c) {
                let mut j = st;
                while j < s.len() && ident_cont(s[j]) {
                    j += 1;
                }
                self.i = j;
                self.text = text(st, j);
                let low = self.text.to_ascii_lowercase();
                return match Tag::parse(&low) {
                    Some(t) => Tok::Tag(t, low),
                    None => Tok::Ident(low),
                };
            }
            if c.is_ascii_digit() {
                // decinteger: digit (_? digit)*
                let mut j = st + 1;
                while j < s.len()
                    && (s[j].is_ascii_digit()
                        || (s[j] == b'_' && s.get(j + 1).is_some_and(u8::is_ascii_digit)))
                {
                    j += 1;
                }
                if j < s.len() && ident_start(s[j]) {
                    // integer_junk
                    while j < s.len() && ident_cont(s[j]) {
                        j += 1;
                    }
                    self.i = j;
                    self.text = text(st, j);
                    self.error("trailing junk after numeric literal");
                    continue;
                }
                self.i = j;
                self.text = text(st, j);
                let digits: String = self.text.chars().filter(|&c| c != '_').collect();
                let n = match digits.parse::<i32>() {
                    Ok(n) => n,
                    Err(_) => {
                        self.error("integer out of range");
                        0
                    }
                };
                return Tok::Int(n);
            }
            let w = std::str::from_utf8(&s[st..])
                .ok()
                .and_then(|t| t.chars().next());
            let n = w.map_or(1, char::len_utf8);
            self.i = st + n;
            self.text = text(st, st + n);
            return Tok::Char(c);
        }
    }

    fn peek(&mut self) -> &Tok {
        if self.peeked.is_none() {
            let t = self.lex();
            self.peeked = Some(t);
        }
        self.peeked.as_ref().unwrap()
    }

    fn next(&mut self) -> Tok {
        match self.peeked.take() {
            Some(t) => t,
            None => self.lex(),
        }
    }

    /// Consume `c` or fail with a syntax error.
    fn expect(&mut self, c: u8) -> Result<(), ()> {
        match self.next() {
            Tok::Char(x) if x == c => Ok(()),
            _ => self.syntax(),
        }
    }

    fn syntax<T>(&mut self) -> Result<T, ()> {
        self.error("syntax error");
        Err(())
    }

    fn at_identifier(&mut self) -> bool {
        matches!(self.peek(), Tok::Ident(_) | Tok::Tag(..))
    }

    fn at(&mut self, c: u8) -> bool {
        *self.peek() == Tok::Char(c)
    }

    fn identifier(&mut self) -> Result<String, ()> {
        match self.next() {
            Tok::Ident(s) | Tok::Tag(_, s) => Ok(s),
            _ => self.syntax(),
        }
    }

    fn relation_identifier(&mut self) -> Result<Rid, ()> {
        let alias = self.identifier()?;
        let mut occurrence = 1;
        if self.at(b'#') {
            self.next();
            match self.next() {
                Tok::Int(n) => {
                    if n <= 0 {
                        self.error("only positive occurrence numbers are permitted");
                    }
                    occurrence = n;
                }
                _ => return self.syntax(),
            }
        }
        let mut part = None;
        if self.at(b'/') {
            self.next();
            let nsp = self.identifier()?;
            self.expect(b'.')?;
            part = Some((nsp, self.identifier()?));
        }
        let mut plan = None;
        if self.at(b'@') {
            self.next();
            plan = Some(self.identifier()?);
        }
        Ok(Rid {
            alias,
            occurrence,
            part,
            plan,
        })
    }

    fn simple_list(&mut self) -> Result<Vec<Target>, ()> {
        let mut out = Vec::new();
        while self.at_identifier() {
            out.push(Target::Id(self.relation_identifier()?, None));
        }
        Ok(out)
    }

    fn join_order_list(&mut self) -> Result<Vec<Target>, ()> {
        let mut out = Vec::new();
        loop {
            if self.at_identifier() {
                out.push(Target::Id(self.relation_identifier()?, None));
            } else if self.at(b'(') {
                self.next();
                let k = self.join_order_list()?;
                self.expect(b')')?;
                if k.is_empty() {
                    self.error("JOIN_ORDER targets must contain at least one relation identifier");
                }
                out.push(Target::Ordered(k));
            } else if self.at(b'{') {
                self.next();
                let k = self.simple_list()?;
                self.expect(b'}')?;
                if k.is_empty() {
                    self.error("JOIN_ORDER targets must contain at least one relation identifier");
                }
                out.push(Target::Unordered(k));
            } else {
                return Ok(out);
            }
        }
    }

    fn item(&mut self) -> Result<Item, ()> {
        let tag = match self.next() {
            Tok::Tag(t, _) => t,
            _ => return self.syntax(),
        };
        self.expect(b'(')?;
        let targets = match tag {
            Tag::JoinOrder => {
                let t = self.join_order_list()?;
                self.expect(b')')?;
                if t.is_empty() {
                    self.error("JOIN_ORDER must have at least one target");
                }
                t
            }
            Tag::IndexScan | Tag::IndexOnlyScan => {
                let mut t = Vec::new();
                while self.at_identifier() {
                    let r = self.relation_identifier()?;
                    let first = self.identifier()?;
                    let idx = if self.at(b'.') {
                        self.next();
                        (Some(first), self.identifier()?)
                    } else {
                        (None, first)
                    };
                    t.push(Target::Id(r, Some(idx)));
                }
                self.expect(b')')?;
                t
            }
            Tag::BitmapHeapScan | Tag::DoNotScan | Tag::NoGather | Tag::SeqScan | Tag::TidScan => {
                let t = self.simple_list()?;
                self.expect(b')')?;
                t
            }
            _ => {
                let mut t = Vec::new();
                loop {
                    if self.at_identifier() {
                        t.push(Target::Id(self.relation_identifier()?, None));
                    } else if self.at(b'(') {
                        self.next();
                        let k = self.simple_list()?;
                        self.expect(b')')?;
                        t.push(Target::Ordered(k));
                    } else {
                        break;
                    }
                }
                self.expect(b')')?;
                if tag == Tag::ForeignJoin
                    && t.iter()
                        .any(|x| !matches!(x, Target::Ordered(k) if k.len() >= 2))
                {
                    self.error(
                        "FOREIGN_JOIN targets must contain more than one relation identifier",
                    );
                }
                t
            }
        };
        Ok(Item { tag, targets })
    }
}

/// `pgpa_parse`: the advice items, or the error text.
pub fn parse(s: &str) -> Result<Vec<Item>, String> {
    let mut p = Parser {
        s: s.as_bytes(),
        i: 0,
        text: String::new(),
        err: None,
        peeked: None,
    };
    let mut items = Vec::new();
    while *p.peek() != Tok::Eof {
        match p.item() {
            Ok(i) => items.push(i),
            Err(()) => break,
        }
    }
    match p.err {
        Some(e) => Err(e),
        None => Ok(items),
    }
}

/// One entry of the trove (`pgpa_trove_entry`): a tag and one target.
#[derive(Clone, Debug)]
pub struct Entry {
    pub tag: Tag,
    pub target: Target,
}

impl Entry {
    /// Made to name no relation (advice not enforced; it keeps its place,
    /// so feedback indexes hold).
    pub(crate) fn disable(&mut self) {
        let none = Rid {
            alias: String::new(),
            occurrence: 0,
            part: None,
            plan: None,
        };
        self.target = Target::Id(none, None);
    }
}

impl std::fmt::Display for Entry {
    /// `pgpa_cstring_trove_entry`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.tag == Tag::JoinOrder {
            write!(f, "JOIN_ORDER{}", self.target)
        } else {
            write!(f, "{}({})", self.tag.name(), self.target)
        }
    }
}

/// `pgpa_build_trove`: the entries in its scan, join and rel slice order.
pub fn trove(items: Vec<Item>) -> Vec<Entry> {
    let (mut scan, mut join, mut rel) = (Vec::new(), Vec::new(), Vec::new());
    for it in items {
        if it.tag == Tag::JoinOrder {
            join.push(Entry {
                tag: it.tag,
                target: Target::Ordered(it.targets),
            });
            continue;
        }
        let slice = if it.tag.is_scan() {
            &mut scan
        } else if it.tag.is_rel() {
            &mut rel
        } else {
            &mut join
        };
        slice.extend(it.targets.into_iter().map(|target| Entry {
            tag: it.tag,
            target,
        }));
    }
    scan.append(&mut join);
    scan.append(&mut rel);
    scan
}

/// The supplied advice in effect (`pg_plan_advice_get_supplied_query_advice`):
/// pg_stash_advice's stash entry for the query, else `pg_plan_advice.advice`.
pub(crate) fn supplied(ctx: &crate::QueryCtx, sql: &str) -> Option<String> {
    let g = ctx.guc.guc();
    if !g.is_loaded("pg_plan_advice") {
        return None;
    }
    if let Some(s) = crate::stash_advice::advice_for(ctx, &g, sql) {
        return Some(s);
    }
    g.get("pg_plan_advice.advice").filter(|s| !s.is_empty())
}

/// `pgpa_planner_apply_scan_advice`'s scan type for `rid` among the scan
/// entries: the tag and index target, `None` when there is none or they
/// conflict (different tags, or index targets not exactly equal).
fn scan_choice<'e>(entries: &'e [Entry], rid: &Rid) -> Option<(Tag, Option<&'e IndexName>)> {
    let mut found: Option<(Tag, Option<&IndexName>)> = None;
    for e in entries.iter().filter(|e| e.tag.is_scan()) {
        let Target::Id(r, idx) = &e.target else {
            continue;
        };
        if r != rid {
            continue;
        }
        if let Some((t, i)) = found
            && (t != e.tag || (i.is_some() && idx.is_some() && i != idx.as_ref()))
        {
            return None;
        }
        found = Some((e.tag, idx.as_ref()));
    }
    found
}

/// The index of `relid` an index target names.
fn find_index(
    cat: &catalog::CatalogSnapshot,
    relid: storage::Oid,
    (nsp, name): &IndexName,
) -> Option<storage::Oid> {
    cat.indexes_of(relid).map(|i| i.indexrelid).find(|&o| {
        cat.rel(o).is_some_and(|c| {
            c.relname == *name
                && nsp
                    .as_ref()
                    .is_none_or(|n| *n == nspname(cat, c.relnamespace))
        })
    })
}

/// The supplied scan advice (the trove's scan slice), for the planner.
pub(crate) fn scan_entries(ctx: &crate::QueryCtx) -> Vec<Entry> {
    let sql = ctx.session.debug_query_string.borrow().clone();
    let Some(items) = supplied(ctx, &sql).and_then(|s| parse(&s).ok()) else {
        return Vec::new();
    };
    trove(items)
        .into_iter()
        .filter(|e| e.tag.is_scan())
        .collect()
}

/// `pgpa_planner_apply_scan_advice`'s scan type for base relation `rid`
/// (table `relid`): none when the advice conflicts or names an index
/// that isn't there (inapplicable).
pub(crate) fn scan_advice_for(
    cat: &catalog::CatalogSnapshot,
    entries: &[Entry],
    rid: &Rid,
    relid: storage::Oid,
) -> Option<crate::plan::indxpath::ScanAdvice> {
    use crate::plan::indxpath::ScanAdvice as A;
    let (tag, index) = scan_choice(entries, rid)?;
    let idx = || index.and_then(|i| find_index(cat, relid, i));
    Some(match tag {
        Tag::SeqScan => A::Seq,
        Tag::BitmapHeapScan => A::Bitmap,
        Tag::TidScan => A::Tid,
        Tag::DoNotScan => A::None,
        Tag::IndexScan => A::Index(idx()?),
        Tag::IndexOnlyScan => A::IndexOnly(idx()?),
        _ => return None,
    })
}

/// The join strategies advice can pick (`PGS_MERGEJOIN_PLAIN` ...).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Jm {
    Foreign,
    Merge,
    MergeMat,
    Nest,
    NestMat,
    NestMemoize,
    Hash,
}

/// What the supplied advice does to the paths of one proposed join
/// (`pgpa_planner_apply_join_path_advice`): every strategy off (`deny`),
/// or all but `only`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Effect {
    pub deny: bool,
    pub only: Option<Jm>,
    /// Feedback for the entries (index into the entries, `FB_*` flags).
    pub flags: Vec<(usize, u8)>,
}

/// `PGPA_FB_INAPPLICABLE`, `PGPA_FB_CONFLICTING`: the feedback the
/// planner records (matching and failure are found from the plan).
pub(crate) const FB_PARTIAL: u8 = 1;
pub(crate) const FB_FULL: u8 = 2;
pub(crate) const FB_INAPPLICABLE: u8 = 4;
pub(crate) const FB_CONFLICTING: u8 = 8;

/// `pgpa_itm_type`.
#[derive(PartialEq, Eq, Clone, Copy)]
enum Itm {
    Equal,
    KeysAreSubset,
    TargetsAreSubset,
    Intersecting,
    Disjoint,
}

/// `pgpa_identifiers_cover_target`.
fn cover(rids: &[Rid], t: &Target, used: &mut [bool]) -> bool {
    match t {
        Target::Id(r, _) => {
            let mut any = false;
            for (i, x) in rids.iter().enumerate() {
                if x == r {
                    used[i] = true;
                    any = true;
                }
            }
            any
        }
        // (every child is visited: they mark identifiers as used)
        #[allow(clippy::unnecessary_fold)]
        Target::Ordered(k) | Target::Unordered(k) => {
            k.iter().fold(true, |ok, c| cover(rids, c, used) && ok)
        }
    }
}

/// `pgpa_identifiers_match_target`.
fn itm(rids: &[Rid], t: &Target) -> Itm {
    let mut used = vec![false; rids.len()];
    let all_t = cover(rids, t, &mut used);
    let (all, any) = (used.iter().all(|u| *u), used.iter().any(|u| *u));
    match (all, all_t) {
        (true, true) => Itm::Equal,
        (true, false) => Itm::KeysAreSubset,
        (false, true) => Itm::TargetsAreSubset,
        (false, false) if any => Itm::Intersecting,
        _ => Itm::Disjoint,
    }
}

#[derive(PartialEq, Eq)]
enum Jo {
    Permitted,
    Denied,
    Indifferent,
}

/// `pgpa_join_order_permits_join`, and whether the entry is fully
/// matched by this join.
fn order_permits(outer: &[Rid], inner: &[Rid], target: &Target) -> (Jo, bool) {
    let all: Vec<Rid> = outer.iter().chain(inner).cloned().collect();
    let mut target = target;
    let mut sublist = false;
    loop {
        let Target::Ordered(kids) = target else {
            return (Jo::Indifferent, false);
        };
        let mut again = false;
        for c in kids {
            if matches!(c, Target::Id(..)) {
                continue;
            }
            let m = itm(&all, c);
            if m == Itm::Equal || m == Itm::KeysAreSubset {
                if let Target::Ordered(_) = c {
                    if kids.len() != 1 {
                        sublist = true;
                    }
                    target = c;
                    again = true;
                    break;
                }
                // (an unordered list that is the whole target, exactly
                // this join's relations)
                return (
                    Jo::Indifferent,
                    m == Itm::Equal && !sublist && kids.len() == 1,
                );
            }
        }
        if !again {
            break;
        }
    }
    let Target::Ordered(kids) = target else {
        return (Jo::Indifferent, false);
    };
    let length = kids.len();
    let mut outer_length = 1;
    while outer_length <= length {
        let prefix = Target::Ordered(kids[..outer_length].to_vec());
        match itm(outer, &prefix) {
            Itm::Equal => break,
            Itm::TargetsAreSubset => outer_length += 1,
            _ => return (Jo::Denied, false),
        }
    }
    if outer_length < length {
        let eq = itm(inner, &kids[outer_length]) == Itm::Equal;
        let full = !sublist && outer_length + 1 == length && eq;
        return (if eq { Jo::Permitted } else { Jo::Denied }, full);
    }
    if sublist {
        (Jo::Denied, false)
    } else {
        (Jo::Permitted, true)
    }
}

/// `pgpa_opaque_join_permits_join` (FOREIGN_JOIN): whether the join is
/// allowed, and whether the method is restricted (and the entry fully
/// matched).
fn opaque_permits(all: &[Rid], t: &Target) -> (bool, bool) {
    match itm(all, t) {
        Itm::Equal => (true, true),
        Itm::KeysAreSubset | Itm::TargetsAreSubset => (true, false),
        _ => (false, false),
    }
}

/// `pgpa_join_method_permits_join`: whether the join is allowed, and
/// whether the method is restricted.
fn method_permits(outer: &[Rid], inner: &[Rid], t: &Target) -> (bool, bool) {
    match itm(inner, t) {
        Itm::Equal => return (true, true),
        Itm::TargetsAreSubset => return (true, false),
        _ => {}
    }
    match itm(outer, t) {
        Itm::TargetsAreSubset => return (true, false),
        Itm::Equal => return (false, false),
        _ => {}
    }
    if matches!(t, Target::Id(..)) {
        return (false, false);
    }
    let all: Vec<Rid> = outer.iter().chain(inner).cloned().collect();
    (
        matches!(itm(&all, t), Itm::KeysAreSubset | Itm::Equal),
        false,
    )
}

/// `pgpa_semijoin_permits_join`.
fn semijoin_permits(
    outer: &[Rid],
    inner: &[Rid],
    t: &Target,
    outer_nullable: bool,
) -> (bool, bool) {
    match itm(outer, t) {
        Itm::Equal if outer_nullable => return (true, true),
        Itm::TargetsAreSubset => return (true, false),
        _ => {}
    }
    match itm(inner, t) {
        Itm::Equal if !outer_nullable => return (true, true),
        Itm::TargetsAreSubset => return (true, false),
        _ => {}
    }
    let all: Vec<Rid> = outer.iter().chain(inner).cloned().collect();
    (
        matches!(itm(&all, t), Itm::KeysAreSubset | Itm::Equal),
        false,
    )
}

/// The supplied join order, join method, semijoin, gather and
/// partitionwise advice, for the planner.
pub(crate) fn join_advice(ctx: &crate::QueryCtx) -> Vec<Entry> {
    let sql = ctx.session.debug_query_string.borrow().clone();
    let Some(items) = supplied(ctx, &sql).and_then(|s| parse(&s).ok()) else {
        return Vec::new();
    };
    trove(items)
        .into_iter()
        .filter(|e| !e.tag.is_scan())
        .collect()
}

/// The identifiers of a query level's relations by range table index
/// (`pgpa_compute_identifier_by_rti`), the level planned as `plan`.
pub(crate) fn level_rids(
    q: &crate::nodes::Query,
    plan: Option<&str>,
) -> std::collections::HashMap<usize, Rid> {
    let mut rids = std::collections::HashMap::new();
    let mut seen: std::collections::HashMap<&str, i32> = Default::default();
    for (i, rte) in q.rtable.iter().enumerate() {
        if matches!(rte.kind, crate::nodes::RteKind::Join { .. }) {
            continue;
        }
        let n = seen.entry(&rte.eref.aliasname).or_insert(0);
        *n += 1;
        rids.insert(
            i + 1,
            Rid {
                alias: rte.eref.aliasname.clone(),
                occurrence: *n,
                part: None,
                plan: plan.map(str::to_string),
            },
        );
    }
    rids
}

/// `pgpa_planner_apply_join_path_advice` for one proposed join of `outer`
/// and `inner` (identifiers in range table order).
pub(crate) fn join_effect(
    entries: &[Entry],
    outer: &[Rid],
    inner: &[Rid],
    jt: parser::ast::JoinType,
) -> Effect {
    use parser::ast::JoinType as J;
    let all: Vec<Rid> = outer.iter().chain(inner).cloned().collect();
    // (the entries that permit, deny, restrict the method, permit and
    // deny the semijoin strategy)
    let (mut permit, mut deny, mut jm, mut sj_permit, mut sj_deny) =
        (vec![], vec![], vec![], vec![], vec![]);
    let mut flags = Vec::new();
    let (mut mask, mut conflict) = (None, false);
    let mut deny_rel = vec![];
    for (k, e) in entries.iter().enumerate() {
        if itm(&all, &e.target) == Itm::Disjoint {
            continue;
        }
        // a partitionwise join must be done within one side
        // (`jo_deny_rel_indexes`)
        if e.tag == Tag::Partitionwise {
            let within =
                |side: &[Rid]| matches!(itm(side, &e.target), Itm::Equal | Itm::TargetsAreSubset);
            if !within(outer) && !within(inner) {
                deny_rel.push(k);
            }
            continue;
        }
        if e.tag.is_rel() {
            continue;
        }
        flags.push((k, FB_PARTIAL));
        let m = match e.tag {
            Tag::JoinOrder => {
                let (jo, full) = order_permits(outer, inner, &e.target);
                if full {
                    flags.push((k, FB_FULL));
                }
                match jo {
                    Jo::Permitted => permit.push(k),
                    Jo::Denied => deny.push(k),
                    Jo::Indifferent => {}
                }
                continue;
            }
            Tag::ForeignJoin => Jm::Foreign,
            Tag::MergeJoinPlain => Jm::Merge,
            Tag::MergeJoinMaterialize => Jm::MergeMat,
            Tag::NestedLoopPlain => Jm::Nest,
            Tag::NestedLoopMaterialize => Jm::NestMat,
            Tag::NestedLoopMemoize => Jm::NestMemoize,
            Tag::HashJoin => Jm::Hash,
            Tag::SemijoinUnique | Tag::SemijoinNonUnique => {
                let nullable = matches!(jt, J::UniqueOuter | J::RightSemi);
                if itm(outer, &e.target) == Itm::Equal || itm(inner, &e.target) == Itm::Equal {
                    flags.push((k, FB_FULL));
                }
                let (ok, restrict) = semijoin_permits(outer, inner, &e.target, nullable);
                if !ok {
                    deny.push(k);
                } else if restrict {
                    let unique =
                        matches!(jt, J::UniqueInner | J::UniqueOuter | J::UniqueInnerPartial);
                    let non_unique = matches!(jt, J::Semi | J::RightSemi);
                    if !unique && !non_unique {
                        flags.push((k, FB_INAPPLICABLE));
                    } else if (e.tag == Tag::SemijoinUnique) != unique {
                        sj_deny.push(k);
                    } else {
                        sj_permit.push(k);
                    }
                }
                continue;
            }
            _ => continue,
        };
        let (ok, restrict) = match m {
            Jm::Foreign => opaque_permits(&all, &e.target),
            _ => method_permits(outer, inner, &e.target),
        };
        if restrict {
            flags.push((k, FB_FULL));
        }
        if !ok {
            deny.push(k);
        } else if restrict {
            jm.push(k);
            conflict |= mask.is_some_and(|x| x != m);
            mask = Some(m);
        }
    }
    let mut conflicting = |ks: &[usize]| flags.extend(ks.iter().map(|&k| (k, FB_CONFLICTING)));
    if !permit.is_empty() && (!deny.is_empty() || !deny_rel.is_empty()) {
        conflicting(&permit);
        conflicting(&deny);
        conflicting(&deny_rel);
    }
    if conflict {
        conflicting(&jm);
    }
    if !sj_permit.is_empty() && !sj_deny.is_empty() {
        conflicting(&sj_permit);
        conflicting(&sj_deny);
    }
    Effect {
        deny: ((!deny.is_empty() || !deny_rel.is_empty()) && permit.is_empty())
            || (!sj_deny.is_empty() && sj_permit.is_empty()),
        only: mask.filter(|_| !conflict),
        flags,
    }
}

/// `PGS_GATHER`, `PGS_GATHER_MERGE`, `PGS_CONSIDER_NONPARTIAL`: the bits
/// of a relation's `pgs_mask` gather advice can clear.
pub(crate) const PGS_GATHER: u8 = 1;
pub(crate) const PGS_GATHER_MERGE: u8 = 2;
pub(crate) const PGS_NONPARTIAL: u8 = 4;
const PGS_ALL_GATHER: u8 = 7;

fn just_one_rel(t: &Target) -> bool {
    match t {
        Target::Id(..) => true,
        Target::Ordered(k) | Target::Unordered(k) => k.len() == 1,
    }
}

/// The gather part of `pgpa_planner_apply_scan_advice` for a base
/// relation: the gather bits the advice clears, and whether NO_GATHER
/// discards its partial paths.
pub(crate) fn scan_gather_deny(entries: &[Entry], rid: &Rid) -> (u8, bool, Vec<(usize, u8)>) {
    let (mut mask, mut conflict, mut saw_gather, mut saw_no) = (0, false, false, false);
    let mut seen = Vec::new();
    for (k, e) in entries.iter().enumerate() {
        if itm(std::slice::from_ref(rid), &e.target) == Itm::Disjoint {
            continue;
        }
        let m = match e.tag {
            Tag::Gather | Tag::GatherMerge => {
                saw_gather = true;
                match (just_one_rel(&e.target), e.tag) {
                    (false, _) => PGS_NONPARTIAL,
                    (_, Tag::Gather) => PGS_GATHER,
                    _ => PGS_GATHER_MERGE,
                }
            }
            Tag::NoGather => {
                saw_no = true;
                PGS_NONPARTIAL
            }
            _ => continue,
        };
        seen.push(k);
        conflict |= mask != 0 && mask != m;
        mask = m;
    }
    // (GATHER((this other)) and NO_GATHER(this) conflict)
    conflict |= saw_no && saw_gather;
    let deny = if mask != 0 && !conflict {
        PGS_ALL_GATHER & !mask
    } else {
        0
    };
    let flags = match conflict {
        true => seen.into_iter().map(|k| (k, FB_CONFLICTING)).collect(),
        false => Vec::new(),
    };
    (deny, saw_no && !saw_gather, flags)
}

/// PARTITIONWISE advice naming base relation `rid`, which is no
/// inheritance parent: inapplicable, fully matched if it names only it
/// (`pgpa_planner_apply_scan_advice`).
pub(crate) fn pw_inapplicable(entries: &[Entry], rid: &Rid) -> Vec<(usize, u8)> {
    let one = std::slice::from_ref(rid);
    (entries.iter().enumerate())
        .filter(|(_, e)| e.tag == Tag::Partitionwise && itm(one, &e.target) != Itm::Disjoint)
        .map(|(k, e)| {
            let full = if just_one_rel(&e.target) { FB_FULL } else { 0 };
            (k, FB_PARTIAL | FB_INAPPLICABLE | full)
        })
        .collect()
}

/// `pgpa_planner_apply_joinrel_advice` for a join relation of `rids`: the
/// gather bits the advice clears, and the partitionwise outcome (1: only
/// partitionwise, -1: no Append, 0: either).
pub(crate) fn joinrel_deny(entries: &[Entry], rids: &[Rid]) -> (u8, i8, Vec<(usize, u8)>) {
    let (mut gmask, mut gconflict, mut pw, mut pconflict) = (0, false, 0i8, false);
    let (mut gseen, mut pseen) = (Vec::new(), Vec::new());
    for (k, e) in entries.iter().enumerate() {
        let i = itm(rids, &e.target);
        if i == Itm::Disjoint {
            continue;
        }
        let (mut g, mut p) = (0, 0i8);
        match (e.tag, i == Itm::Equal) {
            (Tag::NoGather, _) => g = PGS_NONPARTIAL,
            (Tag::Partitionwise, true) => p = 1,
            (Tag::Gather, true) => g = PGS_GATHER,
            (Tag::GatherMerge, true) => g = PGS_GATHER_MERGE,
            (Tag::Partitionwise, false) => {
                p = -1;
                if i != Itm::TargetsAreSubset {
                    g = PGS_NONPARTIAL;
                }
            }
            (Tag::Gather | Tag::GatherMerge, false) => {
                g = PGS_NONPARTIAL;
                if i != Itm::KeysAreSubset {
                    p = -1;
                }
            }
            _ => continue,
        }
        if g != 0 {
            gseen.push(k);
            gconflict |= gmask != 0 && gmask != g;
            gmask = g;
        }
        if p != 0 {
            pseen.push(k);
            pconflict |= pw != 0 && pw != p;
            pw = p;
        }
    }
    let mut flags: Vec<(usize, u8)> = Vec::new();
    for (c, seen) in [(gconflict, gseen), (pconflict, pseen)] {
        if c {
            flags.extend(seen.into_iter().map(|k| (k, FB_CONFLICTING)));
        }
    }
    (
        if gmask != 0 && !gconflict {
            PGS_ALL_GATHER & !gmask
        } else {
            0
        },
        if pconflict { 0 } else { pw },
        flags,
    )
}

/// The parent of entry `r` that is a table (a UNION ALL member's
/// relations are their own), through sub-partitioned partitions.
fn table_step(cat: &catalog::CatalogSnapshot, lev: &crate::plan::Level, r: usize) -> Option<usize> {
    let rte = |r: usize| lev.rtes.get(r - 1);
    // a sub-partitioned partition: its table's nearest entry before it
    // (expanded depth first, after its parent)
    if rte(r)?.mid {
        let mut relid = rte(r)?.relid;
        while let Some(up) = cat.partition_parent(relid) {
            if let Some(t) = (1..r)
                .rev()
                .find(|&t| rte(t).is_some_and(|x| x.relid == up))
            {
                return Some(t);
            }
            relid = up;
        }
        return None;
    }
    let (parent, _, _) = lev.members.get(&r)?;
    // (a member's direct parent, if a sub-partitioned partition scanned,
    // or a UNION ALL leaf's partitioned table)
    let up = cat.partition_parent(rte(r)?.relid);
    let direct = (*parent + 1..r)
        .rev()
        .find(|&t| rte(t).is_some_and(|x| Some(x.relid) == up));
    let p = direct.unwrap_or(*parent);
    rte(p).is_some_and(|x| x.relid != 0).then_some(p)
}

/// Entry `rti`'s parents that are tables, from the topmost down (none
/// at or above `upto`).
fn table_chain(
    cat: &catalog::CatalogSnapshot,
    lev: &crate::plan::Level,
    rti: usize,
    upto: usize,
) -> Vec<usize> {
    let mut chain = Vec::new();
    let mut r = rti;
    while let Some(p) = table_step(cat, lev, r) {
        if p == upto {
            break;
        }
        chain.push(p);
        r = p;
    }
    chain.reverse();
    chain
}

/// The topmost parent of entry `rti` that is a table; `rti` itself if
/// none.
fn table_top(cat: &catalog::CatalogSnapshot, lev: &crate::plan::Level, rti: usize) -> usize {
    table_chain(cat, lev, rti, 0)
        .first()
        .copied()
        .unwrap_or(rti)
}

/// The plan's relation identifiers, by query level and range table index.
struct Ids {
    /// (level, rti) -> identifier
    rids: Vec<((usize, usize), Rid)>,
}

impl Ids {
    /// `pgpa_create_identifiers_for_planned_stmt`, over our levels: alias
    /// (`eref`), occurrence among the level's entries of that alias, the
    /// partition for inheritance members, and the level's plan name.
    fn of(cat: &catalog::CatalogSnapshot, p: &crate::plan::Planned) -> Ids {
        Ids::of_levels(cat, &p.levels, p.levels.len().saturating_sub(1))
    }

    /// [`Ids::of`] over `levels`, the statement's own level `top`.
    fn of_levels(cat: &catalog::CatalogSnapshot, levels: &[crate::plan::Level], top: usize) -> Ids {
        let mut rids = Vec::new();
        for (l, lev) in levels.iter().enumerate() {
            let mut seen: Vec<(String, i32)> = Vec::new();
            for (i, rte) in lev.rtes.iter().enumerate() {
                let rti = i + 1;
                let result = rte.result.then(|| "*RESULT*".to_string());
                let Some(name) = rte.refname.as_ref().or(result.as_ref()) else {
                    continue;
                };
                if rte.group {
                    continue;
                }
                let top_rti = table_top(cat, lev, rti);
                let (alias, part) = match (top_rti != rti).then_some(top_rti) {
                    Some(parent) => {
                        let pn = lev.rtes.get(parent - 1).and_then(|r| r.refname.clone());
                        let part = cat
                            .rel(rte.relid)
                            .map(|c| (nspname(cat, c.relnamespace), c.relname.clone()));
                        (pn.unwrap_or_else(|| name.clone()), part)
                    }
                    None => (name.clone(), None),
                };
                let occurrence = if part.is_some() {
                    seen.iter().find(|(a, _)| *a == alias).map_or(1, |s| s.1)
                } else {
                    match seen.iter_mut().find(|(a, _)| *a == alias) {
                        Some(s) => {
                            s.1 += 1;
                            s.1
                        }
                        None => {
                            seen.push((alias.clone(), 1));
                            1
                        }
                    }
                };
                rids.push((
                    (l, rti),
                    Rid {
                        alias,
                        occurrence,
                        part,
                        plan: (l != top).then(|| lev.plan_name.clone()).flatten(),
                    },
                ));
            }
        }
        Ids { rids }
    }

    fn get(&self, lvl: usize, rti: usize) -> Option<&Rid> {
        self.rids
            .iter()
            .find(|(k, _)| *k == (lvl, rti))
            .map(|(_, r)| r)
    }

    fn has(&self, r: &Rid) -> bool {
        self.rids.iter().any(|(_, x)| x == r)
    }

    /// The table of a relation identifier.
    fn relid(&self, p: &crate::plan::Planned, r: &Rid) -> Option<storage::Oid> {
        let ((l, rti), _) = self.rids.iter().find(|(_, x)| x == r)?;
        Some(p.levels.get(*l)?.rtes.get(rti - 1)?.relid)
    }
}

fn nspname(cat: &catalog::CatalogSnapshot, nsp: storage::Oid) -> String {
    cat.namespace(nsp)
        .map_or(String::new(), |n| n.nspname.clone())
}

/// What the generator found in the plan, per level.
#[derive(Default)]
struct Walk {
    scans: Vec<(Tag, Rid, Option<IndexName>)>,
    /// Per join problem: the JOIN_ORDER target.
    orders: Vec<Target>,
    /// Join method advice: tag and the inner side's target.
    joins: Vec<(Tag, Vec<Rid>)>,
    /// Relations not under a Gather.
    no_gather: Vec<Rid>,
    /// Gather and Gather Merge nodes: whether it merges, and the
    /// relations beneath.
    gathers: Vec<(bool, Vec<Rid>)>,
    /// SEMIJOIN_UNIQUE / SEMIJOIN_NON_UNIQUE: the relations of the side.
    features: Vec<(Tag, Vec<Rid>)>,
    /// PARTITIONWISE scans: a partitioned table's Append, a partitionwise
    /// join's relations.
    partitionwise: Vec<Vec<Rid>>,
    /// The levels with a relation scanned in the plan.
    scanned: std::collections::BTreeSet<usize>,
    /// DO_NOT_SCAN: the relations of discarded alternative levels.
    do_not_scan: Vec<Rid>,
}

struct Gen<'a> {
    cat: &'a catalog::CatalogSnapshot,
    levels: &'a [crate::plan::Level],
    ids: &'a Ids,
    w: Walk,
    /// Below an unflattened set operation of this level
    /// (`within_setop`): no advice for its relations.
    setop: bool,
    /// Walking the children of an Append of this query level.
    append: Option<usize>,
}

/// An unflattened set operation's node (`pgpa_is_setop_parent`): a
/// SetOp, RecursiveUnion, the Append of a UNION (no appendrel parent, no
/// join relations) or its dummy.
// ponytail: a partitionwise aggregate's Append passes too (stock tells
// it by its empty relids); add a marker on Append if that case matters.
fn setop_parent(p: &Plan) -> bool {
    matches!(
        p,
        Plan::SetOp { .. } | Plan::RecursiveUnion { .. } | Plan::Dummy { upper: true, .. }
    ) || matches!(p, Plan::Append { apprelid: 0, cols, .. } if cols.is_empty())
}

/// A join tree node seen by the generator: a base relation or a join.
enum Jt {
    Rel(Rid),
    /// A partitionwise join's relations (one scan to the join above).
    Set(Vec<Rid>),
    Join(Vec<Jt>),
}

impl Jt {
    fn target(self) -> Target {
        match self {
            Jt::Rel(r) => Target::Id(r, None),
            Jt::Set(rs) => Target::Unordered(rs.into_iter().map(|r| Target::Id(r, None)).collect()),
            Jt::Join(k) => Target::Ordered(k.into_iter().map(Jt::target).collect()),
        }
    }
}

impl Gen<'_> {
    fn scan_rid(&self, p: &Plan, lvl: usize) -> Option<Rid> {
        let rti = match p {
            Plan::SeqScan { scanrelid, .. }
            | Plan::IndexScan { scanrelid, .. }
            | Plan::BitmapHeapScan { scanrelid, .. }
            | Plan::TidScan { scanrelid, .. }
            | Plan::ValuesScan { scanrelid, .. }
            | Plan::FunctionScan { scanrelid, .. }
            | Plan::TableFuncScan { scanrelid, .. }
            | Plan::CteScan { scanrelid, .. }
            | Plan::WorkTableScan { scanrelid, .. } => *scanrelid,
            _ => return None,
        };
        self.ids.get(lvl, rti).cloned()
    }

    /// Walk below a join (or at a level's top), returning the join tree
    /// of the relations it joins.
    fn tree(&mut self, p: &Plan, lvl: usize, under_gather: bool) -> Option<Jt> {
        if !self.setop && setop_parent(p) {
            self.setop = true;
            self.tree(p, lvl, under_gather);
            self.setop = false;
            return None;
        }
        // (nothing to advise within a set operation, not even NO_GATHER)
        let gathered = under_gather || self.setop;
        match p {
            Plan::SeqScan { .. }
            | Plan::IndexScan { .. }
            | Plan::BitmapHeapScan { .. }
            | Plan::TidScan { .. }
            | Plan::ValuesScan { .. }
            | Plan::FunctionScan { .. }
            | Plan::TableFuncScan { .. }
            | Plan::CteScan { .. }
            | Plan::WorkTableScan { .. } => {
                let r = self.scan_rid(p, lvl)?;
                self.w.scanned.insert(lvl);
                let (tag, idx) = match p {
                    Plan::SeqScan { sample: None, .. } => (Some(Tag::SeqScan), None),
                    Plan::IndexScan {
                        index, index_only, ..
                    } => {
                        let idx = (self.cat.rel(index.indexid))
                            .map(|c| (Some(nspname(self.cat, c.relnamespace)), c.relname.clone()));
                        (
                            Some(if *index_only {
                                Tag::IndexOnlyScan
                            } else {
                                Tag::IndexScan
                            }),
                            idx,
                        )
                    }
                    Plan::BitmapHeapScan { .. } => (Some(Tag::BitmapHeapScan), None),
                    Plan::TidScan { .. } => (Some(Tag::TidScan), None),
                    _ => (None, None),
                };
                if let Some(t) = tag {
                    self.w.scans.push((t, r.clone(), idx));
                }
                if !gathered {
                    self.w.no_gather.push(r.clone());
                }
                // a partition scanned alone: its Append elided (setrefs.c),
                // still a partitionwise scan of the table
                if let Some(parent) = self.table_parent(p, lvl)
                    && self.append != Some(lvl)
                    && let Some(pr) = self.ids.get(lvl, parent).cloned()
                {
                    self.merged_appends(std::slice::from_ref(p), lvl, parent);
                    self.w.partitionwise.push(vec![pr.clone()]);
                    if !gathered {
                        self.w.no_gather.push(pr.clone());
                    }
                    return Some(Jt::Rel(pr));
                }
                Some(Jt::Rel(r))
            }
            Plan::NestLoop {
                outer,
                inner,
                jointype,
                ..
            }
            | Plan::HashJoin {
                outer,
                inner,
                jointype,
                ..
            }
            | Plan::MergeJoin {
                outer,
                inner,
                jointype,
                ..
            } => {
                use parser::ast::JoinType as J;
                let (tag, inner_plan) = self.join_method(p, inner);
                // pgpa_decompose_join: a semijoin made an inner join by
                // making one side unique, or done as a semijoin
                let feature = |unique: bool, semi: bool| match (unique, semi) {
                    (true, _) => Some(Tag::SemijoinUnique),
                    (_, true) => Some(Tag::SemijoinNonUnique),
                    _ => None,
                };
                let o = self.tree(outer, lvl, gathered);
                if let (Some(t), Some(o)) =
                    (feature(sj_unique(outer), *jointype == J::RightSemi), &o)
                {
                    let mut rs = Vec::new();
                    flatten(o, &mut rs);
                    self.w.features.push((t, rs));
                }
                let i = self.tree(inner_plan, lvl, gathered);
                if let (Some(t), Some(i)) =
                    (feature(sj_unique(inner_plan), *jointype == J::Semi), &i)
                {
                    let mut rs = Vec::new();
                    flatten(i, &mut rs);
                    self.w.features.push((t, rs));
                }
                let (o, i) = (o?, i?);
                let mut inner_rels = Vec::new();
                flatten(&i, &mut inner_rels);
                self.w.joins.push((tag, inner_rels));
                let mut kids = match o {
                    Jt::Join(k) => k,
                    r => vec![r],
                };
                kids.push(i);
                Some(Jt::Join(kids))
            }
            Plan::Gather {
                child,
                single_copy,
                merge,
                ..
            } => {
                let t = self.tree(child, lvl, true);
                // (single copy Gathers come from debug_parallel_query)
                if !single_copy && let Some(t) = &t {
                    let mut rs = Vec::new();
                    flatten(t, &mut rs);
                    self.w.gathers.push((!merge.is_empty(), rs));
                }
                t
            }
            // the scan of a level without FROM (its RTE_RESULT)
            Plan::Result { child: None, .. } => {
                let lev = self.levels.get(lvl)?;
                let rti = lev.rtes.iter().position(|r| r.result)? + 1;
                let r = self.ids.get(lvl, rti)?.clone();
                if !gathered {
                    self.w.no_gather.push(r.clone());
                }
                Some(Jt::Rel(r))
            }
            // a Result replacing a scan or join (no rows)
            Plan::Dummy {
                relids,
                upper: false,
                ..
            } => {
                let rs: Vec<Rid> = (relids.iter())
                    .filter_map(|&r| self.ids.get(lvl, r).cloned())
                    .collect();
                if !gathered {
                    self.w.no_gather.extend(rs.iter().cloned());
                }
                match &rs[..] {
                    [r] => Some(Jt::Rel(r.clone())),
                    _ => None,
                }
            }
            // an appendrel's scan (partitions, inheritance children, a
            // flattened UNION ALL) or a partitionwise join: one scan for
            // the join problem above; each child its own problem, with no
            // query features from above (pgpa_walk_recursively's
            // extraplans)
            Plan::Append {
                children,
                apprelid,
                cols,
                aware,
                ..
            } => {
                let rs: Vec<Rid> = if *apprelid > 0 {
                    self.ids.get(lvl, *apprelid).cloned().into_iter().collect()
                } else {
                    (cols.iter())
                        .filter_map(|&r| self.ids.get(lvl, r as usize).cloned())
                        .collect()
                };
                let table = *apprelid == 0
                    || (self.levels.get(lvl))
                        .and_then(|l| l.rtes.get(apprelid - 1))
                        .is_some_and(|r| r.relid != 0);
                if *apprelid > 0 {
                    self.merged_appends(children, lvl, *apprelid);
                }
                if table && !rs.is_empty() {
                    self.w.partitionwise.push(rs.clone());
                }
                if !gathered {
                    self.w.no_gather.extend(rs.iter().cloned());
                }
                let saved = self.append.replace(lvl);
                let first_partial = aware.unwrap_or(0);
                for (i, c) in children.iter().enumerate() {
                    // (a Parallel Append's non-partial children aren't
                    // partial paths: NO_GATHER for them too)
                    self.level(c, lvl, under_gather && i >= first_partial);
                }
                self.append = saved;
                match &rs[..] {
                    [] => None,
                    [r] => Some(Jt::Rel(r.clone())),
                    _ => Some(Jt::Set(rs)),
                }
            }
            // a set operation's output (no relation of its own)
            Plan::SubqueryScan {
                child, level: None, ..
            } => self.tree(child, lvl, under_gather),
            Plan::SubqueryScan {
                child,
                level,
                scanrelid,
                ..
            } => {
                // (a RESULT entry is our FROM-less subquery: stock's
                // RTE_RESULT, no query level of its own)
                let result = (self.levels.get(lvl))
                    .and_then(|l| l.rtes.get(scanrelid - 1))
                    .is_some_and(|r| r.refname.as_deref() == Some("*RESULT*"));
                if !result {
                    // (a set operation doesn't span a query level)
                    let setop = std::mem::take(&mut self.setop);
                    self.level(child, level.unwrap_or(lvl), under_gather);
                    self.setop = setop;
                }
                let r = self.ids.get(lvl, *scanrelid)?.clone();
                if !gathered {
                    self.w.no_gather.push(r.clone());
                }
                Some(Jt::Rel(r))
            }
            _ => {
                let mut found = None;
                for c in crate::explain::same_level_children(p) {
                    let t = self.tree(c, lvl, under_gather);
                    if found.is_none() {
                        found = t;
                    }
                }
                found
            }
        }
    }

    /// A join's method tag and the plan of its inner relation (below any
    /// Hash, Material or Memoize).
    fn join_method<'p>(&self, j: &Plan, inner: &'p Plan) -> (Tag, &'p Plan) {
        let (m, p) = join_tag(j, inner);
        let tag = match m {
            Jm::Merge => Tag::MergeJoinPlain,
            Jm::MergeMat => Tag::MergeJoinMaterialize,
            Jm::Nest => Tag::NestedLoopPlain,
            Jm::NestMat => Tag::NestedLoopMaterialize,
            Jm::NestMemoize => Tag::NestedLoopMemoize,
            Jm::Hash => Tag::HashJoin,
            Jm::Foreign => Tag::ForeignJoin,
        };
        (tag, p)
    }

    fn level(&mut self, p: &Plan, lvl: usize, gathered: bool) {
        if let Some(Jt::Join(k)) = self.tree(p, lvl, gathered) {
            self.w.orders.push(Jt::Join(k).target());
        }
    }

    /// The appendrels below `upto` whose Appends were merged into its
    /// (`child_append_relid_sets`): its members' parents that are
    /// tables, each a partitionwise scan.
    fn merged_appends(&mut self, children: &[Plan], lvl: usize, upto: usize) {
        let Some(lev) = self.levels.get(lvl) else {
            return;
        };
        let mut seen = Vec::new();
        for c in children {
            let rti = match c {
                Plan::SeqScan { scanrelid, .. }
                | Plan::IndexScan { scanrelid, .. }
                | Plan::BitmapHeapScan { scanrelid, .. }
                | Plan::TidScan { scanrelid, .. } => *scanrelid,
                _ => continue,
            };
            for t in table_chain(self.cat, lev, rti, upto) {
                if !seen.contains(&t) {
                    seen.push(t);
                }
            }
        }
        for t in seen {
            if let Some(r) = self.ids.get(lvl, t) {
                self.w.partitionwise.push(vec![r.clone()]);
            }
        }
    }

    /// A partition's (or inheritance child's) topmost parent that is a
    /// table, for a scan.
    fn table_parent(&self, p: &Plan, lvl: usize) -> Option<usize> {
        let rti = match p {
            Plan::SeqScan { scanrelid, .. }
            | Plan::IndexScan { scanrelid, .. }
            | Plan::BitmapHeapScan { scanrelid, .. }
            | Plan::TidScan { scanrelid, .. } => *scanrelid,
            _ => return None,
        };
        let top = table_top(self.cat, self.levels.get(lvl)?, rti);
        (top != rti).then_some(top)
    }
}

/// `pgpa_descend_any_unique` (through a merge join's Sort or a Gather):
/// the side is made unique for a semijoin.
fn sj_unique(mut p: &Plan) -> bool {
    loop {
        p = match p {
            Plan::Sort { child, .. } | Plan::Gather { child, .. } => child,
            Plan::Unique { .. } => return true,
            Plan::Agg { split, .. } => return *split == crate::nodes::AggSplit::Simple,
            _ => return false,
        }
    }
}

fn flatten(t: &Jt, out: &mut Vec<Rid>) {
    match t {
        Jt::Rel(r) => out.push(r.clone()),
        Jt::Set(rs) => out.extend(rs.iter().cloned()),
        Jt::Join(k) => k.iter().for_each(|k| flatten(k, out)),
    }
}

/// `pgpa_output_advice`: the advice a plan would generate, one item per
/// line in stock's tag order.
fn generate(w: &Walk) -> String {
    let mut out = String::new();
    let mut line = |tag: Tag, targets: Vec<String>| {
        if !targets.is_empty() {
            out.push_str(&format!("{}({})\n", tag.name(), targets.join(" ")));
        }
    };
    for o in &w.orders {
        let Target::Ordered(k) = o else { continue };
        line(Tag::JoinOrder, k.iter().map(ToString::to_string).collect());
    }
    let rels = |rs: &[Rid]| match rs {
        [r] => r.to_string(),
        rs => format!(
            "({})",
            rs.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" ")
        ),
    };
    for tag in [
        Tag::MergeJoinPlain,
        Tag::MergeJoinMaterialize,
        Tag::NestedLoopPlain,
        Tag::NestedLoopMaterialize,
        Tag::NestedLoopMemoize,
        Tag::HashJoin,
    ] {
        line(
            tag,
            w.joins
                .iter()
                .filter(|j| j.0 == tag)
                .map(|j| rels(&j.1))
                .collect(),
        );
    }
    for tag in [
        Tag::SeqScan,
        Tag::BitmapHeapScan,
        Tag::IndexScan,
        Tag::IndexOnlyScan,
        Tag::Partitionwise,
        Tag::TidScan,
    ] {
        if tag == Tag::Partitionwise {
            line(tag, w.partitionwise.iter().map(|rs| rels(rs)).collect());
            continue;
        }
        line(
            tag,
            w.scans
                .iter()
                .filter(|s| s.0 == tag)
                .map(|s| Target::Id(s.1.clone(), s.2.clone()).to_string())
                .collect(),
        );
    }
    for (tag, merge) in [(Tag::Gather, false), (Tag::GatherMerge, true)] {
        line(
            tag,
            (w.gathers.iter())
                .filter(|g| g.0 == merge)
                .map(|g| rels(&g.1))
                .collect(),
        );
    }
    for tag in [Tag::SemijoinNonUnique, Tag::SemijoinUnique] {
        line(
            tag,
            (w.features.iter())
                .filter(|f| f.0 == tag)
                .map(|f| rels(&f.1))
                .collect(),
        );
    }
    line(
        Tag::NoGather,
        w.no_gather.iter().map(ToString::to_string).collect(),
    );
    line(
        Tag::DoNotScan,
        w.do_not_scan.iter().map(ToString::to_string).collect(),
    );
    if out.ends_with('\n') {
        out.pop();
    }
    out
}

/// What EXPLAIN shows for pg_plan_advice (pg_plan_advice_explain_per_plan_hook):
/// the supplied advice's feedback, and with PLAN_ADVICE the generated advice.
pub(crate) fn explain(
    ctx: &crate::QueryCtx,
    p: &crate::plan::Planned,
    subs: &[&crate::nodes::SubPlan],
    sql: &str,
    plan_advice: bool,
    executing: bool,
    fb: &[u8],
) -> (Option<String>, Option<String>) {
    let g = ctx.guc.guc();
    if !g.is_loaded("pg_plan_advice") {
        return (None, None);
    }
    // a prepared statement was planned outside EXPLAIN: no details kept
    // unless always_store_advice_details (pgpa_planner_setup)
    if executing && !g.bool("pg_plan_advice.always_store_advice_details") {
        return (None, None);
    }
    let always = g.bool("pg_plan_advice.always_explain_supplied_advice");
    drop(g);
    let ids = Ids::of(ctx.catalog, p);
    let mut walker = Gen {
        cat: ctx.catalog,
        levels: &p.levels,
        ids: &ids,
        w: Walk::default(),
        setop: false,
        append: None,
    };
    let top = p.levels.len().saturating_sub(1);
    walker.level(&p.plan, top, false);
    for sp in subs {
        walker.level(&sp.plan, sp.level, false);
    }
    // pgpa_classify_alternative_subplans: of plans (by name: a level we
    // planned twice is one) that are alternatives to one another, those
    // with no relation scanned were discarded; DO_NOT_SCAN their
    // relations when another one was chosen
    let lv = &p.levels;
    let chosen = |name: &Option<String>| {
        (0..lv.len()).any(|l| lv[l].plan_name == *name && walker.w.scanned.contains(&l))
    };
    let mut dns = Vec::new();
    for (l, lev) in lv.iter().enumerate() {
        let others = (lv.iter())
            .filter(|o| o.alternative == lev.alternative && o.plan_name != lev.plan_name);
        if !chosen(&lev.plan_name) && others.into_iter().any(|o| chosen(&o.plan_name)) {
            for (_, r) in (ids.rids.iter()).filter(|((x, _), _)| *x == l) {
                if !dns.contains(r) {
                    dns.push(r.clone());
                }
            }
        }
    }
    walker.w.do_not_scan = dns;
    // (range table order)
    let pos = |r: &Rid| {
        (ids.rids.iter())
            .find(|(_, x)| x == r)
            .map_or((usize::MAX, 0), |((l, rti), _)| {
                (if *l == top { 0 } else { l + 1 }, *rti)
            })
    };
    walker.w.no_gather.sort_by_key(pos);
    walker
        .w
        .gathers
        .iter_mut()
        .for_each(|g| g.1.sort_by_key(pos));
    (walker.w.features.iter_mut()).for_each(|g| g.1.sort_by_key(pos));
    (walker.w.joins.iter_mut()).for_each(|g| g.1.sort_by_key(pos));
    (walker.w.partitionwise.iter_mut()).for_each(|g| g.sort_by_key(pos));
    let generated = generate(&walker.w);
    let mut feedback = None;
    if let Some(s) = supplied(ctx, sql)
        && (always || plan_advice)
        && let Ok(items) = parse(&s)
        && !items.is_empty()
    {
        let mut buf = String::new();
        let lines: Vec<&str> = generated.lines().collect();
        let entries = trove(items);
        let mut k = 0;
        for e in &entries {
            let mut rids = Vec::new();
            e.target.rids(&mut rids);
            // what planning found (scan advice: from the plan's relations)
            let fb = if e.tag.is_scan() {
                match &e.target {
                    Target::Id(r, idx) if ids.has(r) => {
                        let inapplicable = idx.as_ref().is_some_and(|i| {
                            ids.relid(p, r)
                                .is_some_and(|rel| find_index(ctx.catalog, rel, i).is_none())
                        });
                        (inapplicable as u8 * FB_INAPPLICABLE)
                            | (scan_choice(&entries, r).is_none() as u8 * FB_CONFLICTING)
                    }
                    _ => 0,
                }
            } else {
                k += 1;
                fb.get(k - 1).copied().unwrap_or(0)
            };
            // join advice: as the join search matched it; scan and rel
            // advice: by the plan's relations (overlapping rel advice is
            // partly matched)
            let (matched, partial) = if e.tag.is_scan() || e.tag.is_rel() {
                (
                    !rids.is_empty() && rids.iter().all(|r| ids.has(r)),
                    e.tag.is_rel() && rids.iter().any(|r| ids.has(r)),
                )
            } else {
                (fb & FB_FULL != 0, fb & FB_PARTIAL != 0)
            };
            let mut flags = match (matched, partial) {
                (true, _) => "matched",
                (_, true) => "partially matched",
                _ => "not matched",
            }
            .to_string();
            if fb & FB_INAPPLICABLE != 0 {
                flags.push_str(", inapplicable");
            }
            if fb & FB_CONFLICTING != 0 {
                flags.push_str(", conflicting");
            }
            let would = if e.tag == Tag::JoinOrder {
                let Target::Ordered(t) = &e.target else {
                    unreachable!()
                };
                walker.w.orders.iter().any(|o| order_matches(o, t) > 0)
            } else {
                would_advise(&lines, e)
            };
            if matched && !would {
                flags.push_str(", failed");
            }
            buf.push_str(&format!("{e} /* {flags} */\n"));
        }
        feedback = Some(buf);
    }
    (feedback, plan_advice.then_some(wrap(&generated)))
}

/// The generated advice wrapped as stock's output (`pgpa_maybe_linebreak`,
/// wrap column 76): a possible break before each space between targets
/// and after an item's closing parenthesis (not NO_GATHER's or
/// DO_NOT_SCAN's); past the column, the line breaks at the previous one.
fn wrap(generated: &str) -> String {
    const WRAP: usize = 76;
    let mut buf = String::new();
    let mut cursor = 0;
    let mut brk = |buf: &mut String| {
        let line_start = buf.rfind('\n').map_or(0, |i| i + 1);
        let save = std::mem::replace(&mut cursor, buf.len());
        if buf.len() - line_start > WRAP && save > line_start {
            buf.insert(save, '\n');
            cursor += 1;
        }
    };
    for (n, line) in generated.lines().enumerate() {
        if n > 0 {
            buf.push('\n');
        }
        let mut quoted = false;
        let mut depth = 0;
        for c in line.chars() {
            match c {
                '"' => quoted = !quoted,
                '(' if !quoted => depth += 1,
                ')' if !quoted => depth -= 1,
                ' ' if !quoted && depth > 0 => brk(&mut buf),
                _ => {}
            }
            buf.push(c);
        }
        if !line.starts_with("NO_GATHER(") && !line.starts_with("DO_NOT_SCAN(") {
            brk(&mut buf);
        }
    }
    if generated.ends_with('\n') {
        buf.push('\n');
    }
    buf
}

/// The plan nodes the supplied advice disabled (their path's own
/// `disabled_nodes`, for EXPLAIN's "Disabled: true"), found again from
/// the finished plan with the planner's own tests: a scan not of the
/// advised type, a join its order/method/semijoin advice denies, a
/// Gather or Gather Merge the relation's gather advice forbids, and a
/// non-partial scan or join of a relation that must be gathered.
/// ponytail: recomputed, not carried on `Plan` (no per-node field).
/// The nodes of `plan` (query level `level` among `levels`, the
/// statement's own still being planned) the advice `entries` disables:
/// a SubPlan's `disabled_nodes`.
pub(crate) fn plan_disabled(
    cat: &catalog::CatalogSnapshot,
    levels: &[crate::plan::Level],
    entries: &[Entry],
    plan: &Plan,
    level: usize,
) -> u32 {
    let ids = Ids::of_levels(cat, levels, usize::MAX);
    let mut out = std::collections::HashSet::new();
    let mut w = Off {
        cat,
        ids: &ids,
        entries,
        out: &mut out,
        kid: false,
    };
    w.walk(plan, level, false);
    out.len() as u32
}

pub(crate) fn disabled_nodes(
    ctx: &crate::QueryCtx,
    p: &crate::plan::Planned,
    sql: &str,
) -> std::collections::HashSet<*const Plan> {
    let mut out = std::collections::HashSet::new();
    if !ctx.guc.guc().is_loaded("pg_plan_advice") {
        return out;
    }
    let Some(items) = supplied(ctx, sql).and_then(|s| parse(&s).ok()) else {
        return out;
    };
    let mut entries = trove(items);
    let ids = Ids::of(ctx.catalog, p);
    let top = p.levels.len().saturating_sub(1);
    // (inapplicable PARTITIONWISE advice, as the planner neutralized it:
    // naming a relation that is no inheritance parent)
    for ((l, rti), rid) in &ids.rids {
        let parent = (p.levels[*l].members.values()).any(|(parent, _, _)| parent == rti);
        if rid.part.is_none() && !parent {
            for (k, _) in pw_inapplicable(&entries, rid) {
                entries[k].disable();
            }
        }
    }
    let mut w = Off {
        cat: ctx.catalog,
        ids: &ids,
        entries: &entries,
        out: &mut out,
        kid: false,
    };
    w.walk(&p.plan, top, false);
    out
}

struct Off<'a> {
    cat: &'a catalog::CatalogSnapshot,
    ids: &'a Ids,
    entries: &'a [Entry],
    out: &'a mut std::collections::HashSet<*const Plan>,
    /// Below a partitionwise join's Append: its child joins join
    /// partitions.
    kid: bool,
}

impl Off<'_> {
    /// The relations below `p` at its level (inheritance members as
    /// their parent), marking the disabled nodes.
    fn walk(&mut self, p: &Plan, lvl: usize, gathered: bool) -> Vec<Rid> {
        match p {
            Plan::SeqScan {
                scanrelid,
                parallel,
                ..
            }
            | Plan::TidScan {
                scanrelid,
                parallel,
                ..
            } => self.scan(p, lvl, *scanrelid, *parallel > 0),
            Plan::IndexScan { scanrelid, .. } | Plan::BitmapHeapScan { scanrelid, .. } => {
                self.scan(p, lvl, *scanrelid, gathered)
            }
            Plan::ValuesScan { scanrelid, .. }
            | Plan::FunctionScan { scanrelid, .. }
            | Plan::TableFuncScan { scanrelid, .. }
            | Plan::CteScan { scanrelid, .. }
            | Plan::WorkTableScan { scanrelid, .. } => {
                self.ids.get(lvl, *scanrelid).cloned().into_iter().collect()
            }
            Plan::NestLoop {
                outer,
                inner,
                jointype,
                ..
            }
            | Plan::HashJoin {
                outer,
                inner,
                jointype,
                ..
            }
            | Plan::MergeJoin {
                outer,
                inner,
                jointype,
                ..
            } => {
                let o = self.walk(outer, lvl, gathered);
                let (m, ip) = join_tag(p, inner);
                let i = self.walk(ip, lvl, gathered);
                let all: Vec<Rid> = o.iter().chain(&i).cloned().collect();
                if !o.is_empty() && !i.is_empty() {
                    let e = join_effect(self.entries, &o, &i, *jointype);
                    let (gdeny, pw, _) = joinrel_deny(self.entries, &all);
                    let nonpartial = !gathered && gdeny & PGS_NONPARTIAL != 0;
                    if e.deny || e.only.is_some_and(|j| j != m) || nonpartial || pw > 0 {
                        self.out.insert(p);
                    }
                }
                all
            }
            Plan::Gather {
                child,
                merge,
                single_copy,
                ..
            } => {
                let rs = self.walk(child, lvl, true);
                if !single_copy && !rs.is_empty() {
                    let deny = match &rs[..] {
                        [r] => scan_gather_deny(self.entries, r).0,
                        _ => joinrel_deny(self.entries, &rs).0,
                    };
                    let bit = if merge.is_empty() {
                        PGS_GATHER
                    } else {
                        PGS_GATHER_MERGE
                    };
                    if deny & bit != 0 {
                        self.out.insert(p);
                    }
                }
                rs
            }
            Plan::SubqueryScan {
                child,
                level,
                scanrelid,
                ..
            } => {
                let kid = std::mem::take(&mut self.kid);
                self.walk(child, level.unwrap_or(lvl), false);
                self.kid = kid;
                self.ids.get(lvl, *scanrelid).cloned().into_iter().collect()
            }
            // an appendrel's scan: the parent's relation
            Plan::Append {
                children, apprelid, ..
            } if *apprelid > 0 => {
                for c in children {
                    self.walk(c, lvl, gathered);
                }
                self.ids.get(lvl, *apprelid).cloned().into_iter().collect()
            }
            // a partitionwise join: disabled by advice against it
            Plan::Append {
                children,
                apprelid: 0,
                cols,
                ..
            } if !cols.is_empty() => {
                let kid = std::mem::replace(&mut self.kid, true);
                for c in children {
                    self.walk(c, lvl, gathered);
                }
                self.kid = kid;
                let rs: Vec<Rid> = (cols.iter())
                    .filter_map(|&r| self.ids.get(lvl, r as usize).cloned())
                    .collect();
                if !kid && joinrel_deny(self.entries, &rs).1 < 0 {
                    self.out.insert(p);
                }
                rs
            }
            _ => {
                let mut rs: Vec<Rid> = Vec::new();
                for c in crate::explain::same_level_children(p) {
                    for r in self.walk(c, lvl, gathered) {
                        if !rs.contains(&r) {
                            rs.push(r);
                        }
                    }
                }
                rs
            }
        }
    }

    fn scan(&mut self, p: &Plan, lvl: usize, rti: usize, partial: bool) -> Vec<Rid> {
        let Some(rid) = self.ids.get(lvl, rti) else {
            return Vec::new();
        };
        if let Some((tag, index)) = scan_choice(self.entries, rid) {
            let relid = match p {
                Plan::SeqScan { relid, .. }
                | Plan::IndexScan { relid, .. }
                | Plan::BitmapHeapScan { relid, .. }
                | Plan::TidScan { relid, .. } => *relid,
                _ => 0,
            };
            let follows = match (tag, p) {
                (Tag::SeqScan, Plan::SeqScan { .. })
                | (Tag::BitmapHeapScan, Plan::BitmapHeapScan { .. })
                | (Tag::TidScan, Plan::TidScan { .. }) => true,
                (
                    Tag::IndexScan | Tag::IndexOnlyScan,
                    Plan::IndexScan {
                        index: spec,
                        index_only,
                        ..
                    },
                ) => {
                    *index_only == (tag == Tag::IndexOnlyScan)
                        && index.and_then(|i| find_index(self.cat, relid, i)) == Some(spec.indexid)
                }
                _ => false,
            };
            // (a missing index: inapplicable, not enforced)
            let applies = !matches!(tag, Tag::IndexScan | Tag::IndexOnlyScan)
                || index.is_some_and(|i| find_index(self.cat, relid, i).is_some());
            if applies && !follows {
                self.out.insert(p);
            }
        }
        // the identifier joins and gathers know it by: the parent's (a
        // child join's: its own)
        let rid = Rid {
            part: if self.kid { rid.part.clone() } else { None },
            ..rid.clone()
        };
        if !partial && scan_gather_deny(self.entries, &rid).0 & PGS_NONPARTIAL != 0 {
            self.out.insert(p);
        }
        vec![rid]
    }
}

/// A join's method and the plan of its inner relation (below any Hash,
/// Material or Memoize). A Material over a sample scan is the scan's own
/// (`pgpa_is_scan_level_materialize`: the planner adds one only for a
/// sampling method not repeatable across scans).
fn join_tag<'p>(j: &Plan, inner: &'p Plan) -> (Jm, &'p Plan) {
    if let Plan::Material { child, .. } = inner
        && matches!(
            &**child,
            Plan::SeqScan {
                sample: Some(_),
                ..
            }
        )
    {
        return (
            match j {
                Plan::MergeJoin { .. } => Jm::Merge,
                _ => Jm::Nest,
            },
            inner,
        );
    }
    match (j, inner) {
        (Plan::HashJoin { .. }, Plan::Hash { child, .. }) => (Jm::Hash, child),
        (Plan::HashJoin { .. }, _) => (Jm::Hash, inner),
        (Plan::MergeJoin { .. }, Plan::Material { child, .. }) => (Jm::MergeMat, child),
        (Plan::MergeJoin { .. }, _) => (Jm::Merge, inner),
        (_, Plan::Material { child, .. }) => (Jm::NestMat, child),
        (_, Plan::Memoize { child, .. }) => (Jm::NestMemoize, child),
        _ => (Jm::Nest, inner),
    }
}

/// `pgpa_walker_join_order_matches` over a generated join order `uj`
/// (outer first, then the inner members): the members `advice` accounts
/// for, or 0 if it doesn't match.
fn order_matches(uj: &Target, advice: &[Target]) -> usize {
    let Target::Ordered(members) = uj else {
        return 0;
    };
    let mut pos = 0;
    for c in advice {
        if pos >= members.len() || !members_match(members, &mut pos, c) {
            return 0;
        }
    }
    pos
}

fn member_rids(m: &Target) -> std::collections::BTreeSet<String> {
    let mut v = Vec::new();
    m.rids(&mut v);
    v.into_iter().map(ToString::to_string).collect()
}

/// `pgpa_walker_join_order_matches_members`.
fn members_match(members: &[Target], pos: &mut usize, mut t: &Target) -> bool {
    let member = &members[*pos];
    while let Target::Ordered(k) | Target::Unordered(k) = t
        && k.len() == 1
    {
        t = &k[0];
    }
    match t {
        Target::Ordered(k) => {
            if *pos == 0 {
                let n = order_matches(&Target::Ordered(members.to_vec()), k);
                *pos += n;
                return n > 0;
            }
            if let Target::Ordered(nested) = member
                && order_matches(member, k) == nested.len()
            {
                *pos += 1;
                return true;
            }
            false
        }
        Target::Unordered(k) => {
            if !k.iter().all(|c| matches!(c, Target::Id(..))) {
                return false;
            }
            let want = member_rids(t);
            let mut acc = member_rids(member);
            if acc == want {
                *pos += 1;
                return true;
            }
            if *pos != 0 {
                return false;
            }
            let mut ninner = 0;
            while acc.is_subset(&want) && acc != want && ninner + 1 < members.len() {
                ninner += 1;
                acc.extend(member_rids(&members[ninner]));
            }
            if acc == want {
                *pos += 1 + ninner;
                return true;
            }
            false
        }
        Target::Id(..) => {
            if matches!(member, Target::Ordered(_)) || member_rids(member) != member_rids(t) {
                return false;
            }
            *pos += 1;
            true
        }
    }
}

/// `pgpa_walker_would_advise`, approximated: the generated advice has an
/// item with this tag naming this target.
fn would_advise(lines: &[&str], e: &Entry) -> bool {
    let t = e.target.to_string();
    let tag = e.tag.name();
    lines.iter().any(|l| {
        l.strip_prefix(tag)
            .and_then(|r| r.strip_prefix('('))
            .and_then(|r| r.strip_suffix(')'))
            .is_some_and(|args| {
                if e.tag == Tag::JoinOrder {
                    format!("({args})") == t
                } else {
                    // an index named without schema matches any schema
                    args.split(' ').any(|a| a == t)
                        || args.contains(&t)
                        || matches!(&e.target, Target::Id(r, Some((None, i)))
                            if args.contains(&format!("{r} ")) && args.contains(&format!(".{i}")))
                }
            })
    })
}

/// `pg_plan_advice.advice`'s check hook.
pub(crate) fn check_advice(_: &guc::Guc, v: &mut guc::Val) -> Result<(), guc::HookErr> {
    let guc::Val::Str(Some(s)) = v else {
        return Ok(());
    };
    match parse(s) {
        Ok(_) => Ok(()),
        Err(e) => Err(guc::HookErr::detail(errors::Msg {
            id: "Could not parse advice: %s",
            args: errors::args![e],
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_like_stock() {
        // (contrib/pg_plan_advice/expected/partitionwise.out)
        let g = "SEQ_SCAN(pt2/public.pt2a pt3/public.pt3a pt2/public.pt2b pt3/public.pt3b pt2/public.pt2c pt3/public.pt3c)\n\
                 NO_GATHER(pt1 pt2 pt3 pt1/public.pt1a pt1/public.pt1b pt1/public.pt1c pt2/public.pt2a pt2/public.pt2b pt2/public.pt2c pt3/public.pt3a pt3/public.pt3b pt3/public.pt3c)\n";
        assert_eq!(
            wrap(g),
            "SEQ_SCAN(pt2/public.pt2a pt3/public.pt3a pt2/public.pt2b pt3/public.pt3b\n \
             pt2/public.pt2c pt3/public.pt3c)\n\
             NO_GATHER(pt1 pt2 pt3 pt1/public.pt1a pt1/public.pt1b pt1/public.pt1c\n \
             pt2/public.pt2a pt2/public.pt2b pt2/public.pt2c pt3/public.pt3a\n \
             pt3/public.pt3b pt3/public.pt3c)\n"
        );
    }

    #[test]
    fn parse_errors_and_round_trip() {
        let p = |s: &str| {
            parse(s).map(|i| trove(i).iter().map(ToString::to_string).collect::<Vec<_>>())
        };
        assert_eq!(
            p("SEQ_SCAN(\"x\"#2/\"y\".\"z\"@\"t\")").unwrap(),
            ["SEQ_SCAN(x#2/y.z@t)"]
        );
        assert_eq!(p("SEQ_SCAN(x#1_0)").unwrap(), ["SEQ_SCAN(x#10)"]);
        assert_eq!(p("join_order(f d1 d2)").unwrap(), ["JOIN_ORDER(f d1 d2)"]);
        assert_eq!(
            p("JOIN_ORDER()").unwrap_err(),
            "JOIN_ORDER must have at least one target at or near \")\""
        );
        assert_eq!(
            p("SEQ_SCAN(x#1_0_)").unwrap_err(),
            "trailing junk after numeric literal at or near \"1_0_\""
        );
        assert_eq!(
            p("SEQ_SCAN(\"").unwrap_err(),
            "unterminated quoted identifier at end of input"
        );
        assert_eq!(
            p("/*/* stuff */*/").unwrap_err(),
            "syntax error at or near \"*\""
        );
        assert_eq!(
            p("JOIN_ORDER(a ({}))").unwrap_err(),
            "JOIN_ORDER targets must contain at least one relation identifier at or near \"}\""
        );
        assert!(p("/*/*/").unwrap().is_empty());
    }
}
