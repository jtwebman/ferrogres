//! `pg_ndistinct` and `pg_dependencies`: JSON text I/O and the stored
//! byte formats of extended statistics
//! (src/backend/utils/adt/pg_ndistinct.c, pg_dependencies.c,
//! src/backend/statistics/mvdistinct.c, dependencies.c). Values are the
//! bytea payload (no varlena header), as stock stores it.

use crate::json::lex::{Lexer, Sem, Tok, parse};
use crate::{PgError, Result};
use errors::{args, error, sqlstate};

pub const STATS_MAX_DIMENSIONS: usize = 8;
const NDISTINCT_MAGIC: u32 = 0xA352BFA4;
const DEPS_MAGIC: u32 = 0xB4549A2C;
const TYPE_BASIC: u32 = 1;

#[derive(Clone, Debug, PartialEq)]
pub struct NDistinctItem {
    pub ndistinct: f64,
    pub attrs: Vec<i16>,
}

/// One dependency; `attrs` ends with the determined attribute.
#[derive(Clone, Debug, PartialEq)]
pub struct DepItem {
    pub degree: f64,
    pub attrs: Vec<i16>,
}

fn internal(msg: &'static str, a: Vec<errors::Arg>) -> PgError {
    PgError::new(errors::Severity::Error, sqlstate::INTERNAL_ERROR, msg, a)
}

fn u32_at(b: &[u8], p: usize) -> u32 {
    u32::from_le_bytes(b[p..p + 4].try_into().unwrap())
}
fn i16_at(b: &[u8], p: usize) -> i16 {
    i16::from_le_bytes(b[p..p + 2].try_into().unwrap())
}
fn f64_at(b: &[u8], p: usize) -> f64 {
    f64::from_le_bytes(b[p..p + 8].try_into().unwrap())
}

/// `statext_ndistinct_serialize`.
pub fn ndistinct_serialize(items: &[NDistinctItem]) -> Vec<u8> {
    let mut o = Vec::new();
    o.extend(NDISTINCT_MAGIC.to_le_bytes());
    o.extend(TYPE_BASIC.to_le_bytes());
    o.extend((items.len() as u32).to_le_bytes());
    for i in items {
        o.extend(i.ndistinct.to_le_bytes());
        o.extend((i.attrs.len() as i32).to_le_bytes());
        for a in &i.attrs {
            o.extend(a.to_le_bytes());
        }
    }
    o
}

/// `statext_ndistinct_deserialize`.
pub fn ndistinct_deserialize(b: &[u8]) -> Result<Vec<NDistinctItem>> {
    const HDR: usize = 12;
    if b.len() < HDR {
        return Err(internal(
            "invalid MVNDistinct size %zu (expected at least %zu)",
            args![b.len() as u64, HDR as u64],
        ));
    }
    let (magic, ty, n) = (u32_at(b, 0), u32_at(b, 4), u32_at(b, 8));
    if magic != NDISTINCT_MAGIC {
        return Err(internal(
            "invalid ndistinct magic %08x (expected %08x)",
            args![magic, NDISTINCT_MAGIC],
        ));
    }
    if ty != TYPE_BASIC {
        return Err(internal(
            "invalid ndistinct type %d (expected %d)",
            args![ty as i32, TYPE_BASIC as i32],
        ));
    }
    if n == 0 {
        return Err(internal(
            "invalid zero-length item array in MVNDistinct",
            vec![],
        ));
    }
    let min = HDR + n as usize * (8 + 4 + 2 * 2);
    if b.len() < min {
        return Err(internal(
            "invalid MVNDistinct size %zu (expected at least %zu)",
            args![b.len() as u64, min as u64],
        ));
    }
    let mut p = HDR;
    let mut items = Vec::new();
    for _ in 0..n {
        if p + 12 > b.len() {
            break;
        }
        let nd = f64_at(b, p);
        let k = u32_at(b, p + 8) as usize;
        p += 12;
        if k > STATS_MAX_DIMENSIONS || p + 2 * k > b.len() {
            return Err(internal(
                "invalid MVNDistinct size %zu (expected at least %zu)",
                args![b.len() as u64, (p + 2 * k) as u64],
            ));
        }
        let attrs = (0..k).map(|j| i16_at(b, p + 2 * j)).collect();
        p += 2 * k;
        items.push(NDistinctItem {
            ndistinct: nd,
            attrs,
        });
    }
    Ok(items)
}

/// `statext_dependencies_serialize`.
pub fn dependencies_serialize(items: &[DepItem]) -> Vec<u8> {
    let mut o = Vec::new();
    o.extend(DEPS_MAGIC.to_le_bytes());
    o.extend(TYPE_BASIC.to_le_bytes());
    o.extend((items.len() as u32).to_le_bytes());
    for i in items {
        o.extend(i.degree.to_le_bytes());
        o.extend((i.attrs.len() as i16).to_le_bytes());
        for a in &i.attrs {
            o.extend(a.to_le_bytes());
        }
    }
    o
}

/// `statext_dependencies_deserialize`.
pub fn dependencies_deserialize(b: &[u8]) -> Result<Vec<DepItem>> {
    const HDR: usize = 12;
    if b.len() < HDR {
        return Err(internal(
            "invalid MVDependencies size %zu (expected at least %zu)",
            args![b.len() as u64, HDR as u64],
        ));
    }
    let (magic, ty, n) = (u32_at(b, 0), u32_at(b, 4), u32_at(b, 8));
    if magic != DEPS_MAGIC {
        return Err(internal(
            "invalid dependency magic %d (expected %d)",
            args![magic as i32, DEPS_MAGIC as i32],
        ));
    }
    if ty != TYPE_BASIC {
        return Err(internal(
            "invalid dependency type %d (expected %d)",
            args![ty as i32, TYPE_BASIC as i32],
        ));
    }
    if n == 0 {
        return Err(internal(
            "invalid zero-length item array in MVDependencies",
            vec![],
        ));
    }
    let min = HDR + n as usize * (8 + 2 * 3);
    if b.len() < min {
        return Err(internal(
            "invalid dependencies size %zu (expected at least %zu)",
            args![b.len() as u64, min as u64],
        ));
    }
    let mut p = HDR;
    let mut items = Vec::new();
    for _ in 0..n {
        if p + 10 > b.len() {
            break;
        }
        let d = f64_at(b, p);
        let k = i16_at(b, p + 8).max(0) as usize;
        p += 10;
        if k > STATS_MAX_DIMENSIONS || p + 2 * k > b.len() {
            return Err(internal(
                "invalid dependencies size %zu (expected at least %zu)",
                args![b.len() as u64, (p + 2 * k) as u64],
            ));
        }
        let attrs = (0..k).map(|j| i16_at(b, p + 2 * j)).collect();
        p += 2 * k;
        items.push(DepItem { degree: d, attrs });
    }
    Ok(items)
}

/// `statext_ndistinct_validate` / `statext_dependencies_validate`: the
/// first attribute number that is neither in `stxkeys` nor a valid
/// expression number.
pub fn first_bad_attnum(
    attrs: impl Iterator<Item = i16>,
    stxkeys: &[i16],
    numexprs: usize,
) -> Option<i16> {
    let low = -(numexprs as i32);
    attrs
        .into_iter()
        .find(|&a| !((a > 0 && stxkeys.contains(&a)) || (a < 0 && a as i32 >= low)))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum St {
    Start,
    Item,
    Key,
    AttnumList,
    Attnum,
    /// After a scalar-valued key: the key's name.
    Value(&'static str),
    Complete,
}

struct Parser<'a> {
    deps: bool,
    str: &'a str,
    state: St,
    attnums: Vec<i16>,
    ndistinct: i32,
    dependency: i16,
    degree: f64,
    found_attrs: bool,
    found_ndist: bool,
    found_dep: bool,
    found_degree: bool,
    nd_items: Vec<NDistinctItem>,
    dep_items: Vec<DepItem>,
}

const K_ATTRS: &str = "attributes";
const K_NDIST: &str = "ndistinct";
const K_DEP: &str = "dependency";
const K_DEGREE: &str = "degree";

impl Parser<'_> {
    fn err(&self, id: &'static str, a: Vec<errors::Arg>) -> PgError {
        let e = if self.deps {
            error!(
                sqlstate::INVALID_TEXT_REPRESENTATION,
                "malformed pg_dependencies: \"%s\"", self.str
            )
        } else {
            error!(
                sqlstate::INVALID_TEXT_REPRESENTATION,
                "malformed pg_ndistinct: \"%s\"", self.str
            )
        };
        e.detail(id, a)
    }
    fn unexpected(&self, what: &'static str) -> PgError {
        let id = if self.deps {
            "%s of \"pg_dependencies\" found in unexpected parse state: %d."
        } else {
            "%s of \"pg_ndistinct\" found in unexpected parse state: %d."
        };
        internal(id, args![what, self.state_num()])
    }
    fn state_num(&self) -> i32 {
        match self.state {
            St::Start => 0,
            St::Item => 1,
            St::Key => 2,
            St::AttnumList => 3,
            St::Attnum => 4,
            St::Value(_) => 5,
            St::Complete => 6,
        }
    }
}

fn valid_subsequent(prev: i16, cur: i16) -> bool {
    if prev > 0 {
        cur > prev || cur < 0
    } else {
        cur < prev
    }
}

impl Sem for Parser<'_> {
    fn object_start(&mut self, _: &Lexer) -> Result<()> {
        match self.state {
            St::Item => {
                self.state = St::Key;
                Ok(())
            }
            St::Start => Err(self.err("Initial element must be an array.", vec![])),
            St::Key => Err(self.err("A key was expected.", vec![])),
            St::AttnumList => Err(self.err(
                "Value of \"%s\" must be an array of attribute numbers.",
                args![K_ATTRS],
            )),
            St::Attnum => Err(self.err(
                "Attribute lists can only contain attribute numbers.",
                vec![],
            )),
            St::Value(k) => Err(self.err("Value of \"%s\" must be an integer.", args![k])),
            _ => Err(self.unexpected("object start")),
        }
    }

    fn object_end(&mut self, _: &Lexer) -> Result<()> {
        if self.state != St::Key {
            return Err(self.unexpected("object end"));
        }
        let need = |found: bool, k: &'static str, p: &Parser| {
            if found {
                Ok(())
            } else {
                Err(p.err("Item must contain \"%s\" key.", args![k]))
            }
        };
        need(self.found_attrs, K_ATTRS, self)?;
        if self.deps {
            need(self.found_dep, K_DEP, self)?;
            need(self.found_degree, K_DEGREE, self)?;
        } else {
            need(self.found_ndist, K_NDIST, self)?;
        }
        let natts = self.attnums.len();
        let (lo, hi) = if self.deps {
            (1, STATS_MAX_DIMENSIONS - 1)
        } else {
            (2, STATS_MAX_DIMENSIONS)
        };
        if natts < lo || natts > hi {
            return Err(if self.deps {
                self.err(
                    "The \"%s\" key must contain an array of at least %d and no more than %d elements.",
                    args![K_ATTRS, lo as i32, hi as i32],
                )
            } else {
                self.err(
                    "The \"%s\" key must contain an array of at least %d and no more than %d attributes.",
                    args![K_ATTRS, lo as i32, hi as i32],
                )
            });
        }
        let mut attrs = std::mem::take(&mut self.attnums);
        if self.deps {
            if attrs.contains(&self.dependency) {
                return Err(self.err(
                    "Item \"%s\" with value %d has been found in the \"%s\" list.",
                    args![K_DEP, self.dependency as i32, K_ATTRS],
                ));
            }
            attrs.push(self.dependency);
            self.dep_items.push(DepItem {
                degree: self.degree,
                attrs,
            });
        } else {
            self.nd_items.push(NDistinctItem {
                ndistinct: self.ndistinct as f64,
                attrs,
            });
        }
        self.ndistinct = 0;
        self.dependency = 0;
        self.degree = 0.0;
        self.found_attrs = false;
        self.found_ndist = false;
        self.found_dep = false;
        self.found_degree = false;
        self.state = St::Item;
        Ok(())
    }

    fn array_start(&mut self, _: &Lexer) -> Result<()> {
        match self.state {
            St::AttnumList => self.state = St::Attnum,
            St::Start => self.state = St::Item,
            _ => {
                return Err(self.err("Array has been found at an unexpected location.", vec![]));
            }
        }
        Ok(())
    }

    fn array_end(&mut self, _: &Lexer) -> Result<()> {
        match self.state {
            St::Attnum => {
                if !self.attnums.is_empty() {
                    self.state = St::Key;
                    return Ok(());
                }
                Err(self.err("The \"%s\" key must be a non-empty array.", args![K_ATTRS]))
            }
            St::Item => {
                let n = if self.deps {
                    self.dep_items.len()
                } else {
                    self.nd_items.len()
                };
                if n > 0 {
                    self.state = St::Complete;
                    return Ok(());
                }
                Err(self.err("Item array cannot be empty.", vec![]))
            }
            _ => Err(self.unexpected("array end")),
        }
    }

    fn object_field_start(&mut self, _: &Lexer, fname: &str, _: bool) -> Result<()> {
        let (key, found, next): (&'static str, &mut bool, St) = match fname {
            K_ATTRS => (K_ATTRS, &mut self.found_attrs, St::AttnumList),
            K_NDIST if !self.deps => (K_NDIST, &mut self.found_ndist, St::Value(K_NDIST)),
            K_DEP if self.deps => (K_DEP, &mut self.found_dep, St::Value(K_DEP)),
            K_DEGREE if self.deps => (K_DEGREE, &mut self.found_degree, St::Value(K_DEGREE)),
            _ => {
                return Err(if self.deps {
                    self.err(
                        "Only allowed keys are \"%s\", \"%s\", and \"%s\".",
                        args![K_ATTRS, K_DEP, K_DEGREE],
                    )
                } else {
                    self.err(
                        "Only allowed keys are \"%s\" and \"%s\".",
                        args![K_ATTRS, K_NDIST],
                    )
                });
            }
        };
        if *found {
            return Err(self.err("Multiple \"%s\" keys are not allowed.", args![key]));
        }
        *found = true;
        self.state = next;
        Ok(())
    }

    fn array_element_start(&mut self, _: &Lexer, isnull: bool) -> Result<()> {
        match self.state {
            St::Attnum if isnull => Err(self.err("Attribute number array cannot be null.", vec![])),
            St::Item if isnull => Err(self.err("Item list elements cannot be null.", vec![])),
            St::Attnum | St::Item => Ok(()),
            _ => Err(self.unexpected("array element start")),
        }
    }

    fn scalar(&mut self, _: &Lexer, token: Option<String>, _: Tok) -> Result<()> {
        let token = token.unwrap_or_default();
        match self.state {
            St::Attnum => {
                let Ok(attnum) = crate::int2in(&token) else {
                    return Err(self.err("Key \"%s\" has an incorrect value.", args![K_ATTRS]));
                };
                if attnum == 0 || (attnum as i32) < -(STATS_MAX_DIMENSIONS as i32) {
                    return Err(self.err(
                        "Invalid \"%s\" element has been found: %d.",
                        args![K_ATTRS, attnum as i32],
                    ));
                }
                if let Some(&prev) = self.attnums.last()
                    && !valid_subsequent(prev, attnum)
                {
                    return Err(self.err(
                        "Invalid \"%s\" element has been found: %d cannot follow %d.",
                        args![K_ATTRS, attnum as i32, prev as i32],
                    ));
                }
                self.attnums.push(attnum);
                Ok(())
            }
            St::Value(K_NDIST) => match crate::int4in(&token) {
                Ok(v) => {
                    self.ndistinct = v;
                    self.state = St::Key;
                    Ok(())
                }
                Err(_) => Err(self.err("Key \"%s\" has an incorrect value.", args![K_NDIST])),
            },
            St::Value(K_DEP) => {
                let Ok(v) = crate::int2in(&token) else {
                    return Err(self.err("Key \"%s\" has an incorrect value.", args![K_DEP]));
                };
                if v == 0 || (v as i32) < -(STATS_MAX_DIMENSIONS as i32) {
                    return Err(self.err(
                        "Key \"%s\" has an incorrect value: %d.",
                        args![K_DEP, v as i32],
                    ));
                }
                self.dependency = v;
                self.state = St::Key;
                Ok(())
            }
            St::Value(K_DEGREE) => match crate::float8in(&token) {
                Ok(v) => {
                    self.degree = v;
                    self.state = St::Key;
                    Ok(())
                }
                Err(_) => Err(self.err("Key \"%s\" has an incorrect value.", args![K_DEGREE])),
            },
            _ => Err(self.err("Unexpected scalar has been found.", vec![])),
        }
    }
}

fn parse_stats(s: &str, deps: bool) -> Result<Parser<'_>> {
    let mut p = Parser {
        deps,
        str: s,
        state: St::Start,
        attnums: vec![],
        ndistinct: 0,
        dependency: 0,
        degree: 0.0,
        found_attrs: false,
        found_ndist: false,
        found_dep: false,
        found_degree: false,
        nd_items: vec![],
        dep_items: vec![],
    };
    let mut lex = Lexer::new(s, true);
    match parse(&mut lex, &mut p) {
        Ok(()) => {}
        Err(crate::json::lex::Fail::Sem(e)) => return Err(*e),
        Err(_) => return Err(p.err("Input data must be valid JSON.", vec![])),
    }
    match p.state {
        St::Complete => Ok(p),
        St::Start => Err(p.err("Value cannot be empty.", vec![])),
        _ => {
            let n = p.state_num();
            Err(p.err("Unexpected end state has been found: %d.", args![n]))
        }
    }
}

fn attnum_list(a: &[i16]) -> String {
    a.iter()
        .map(|x| x.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// `pg_ndistinct_in`.
pub fn pg_ndistinct_in(s: &str) -> Result<Vec<u8>> {
    let p = parse_stats(s, false)?;
    let items = &p.nd_items;
    let mut most = (0, 0);
    for (i, it) in items.iter().enumerate() {
        if items[..i].iter().any(|j| j.attrs == it.attrs) {
            return Err(p.err(
                "Duplicated \"%s\" array has been found: [%s].",
                args![K_ATTRS, attnum_list(&it.attrs)],
            ));
        }
        if it.attrs.len() > most.0 {
            most = (it.attrs.len(), i);
        }
    }
    let reference = &items[most.1];
    for (i, it) in items.iter().enumerate() {
        if i != most.1 && !it.attrs.iter().all(|a| reference.attrs.contains(a)) {
            return Err(p.err(
                "\"%s\" array [%s] must be a subset of array [%s].",
                args![
                    K_ATTRS,
                    attnum_list(&it.attrs),
                    attnum_list(&reference.attrs)
                ],
            ));
        }
    }
    Ok(ndistinct_serialize(items))
}

/// `pg_ndistinct_out`.
pub fn pg_ndistinct_out(b: &[u8]) -> String {
    let items = match ndistinct_deserialize(b) {
        Ok(i) => i,
        Err(e) => return e.message.render(),
    };
    let parts: Vec<String> = items
        .iter()
        .map(|i| {
            format!(
                "{{\"attributes\": [{}], \"ndistinct\": {}}}",
                attnum_list(&i.attrs),
                i.ndistinct as i32
            )
        })
        .collect();
    format!("[{}]", parts.join(", "))
}

/// `pg_dependencies_in`.
pub fn pg_dependencies_in(s: &str) -> Result<Vec<u8>> {
    let p = parse_stats(s, true)?;
    let items = &p.dep_items;
    for (i, it) in items.iter().enumerate() {
        if items[..i].iter().any(|j| j.attrs == it.attrs) {
            let n = it.attrs.len();
            return Err(p.err(
                "Duplicated \"%s\" array has been found: [%s] for key \"%s\" and value %d.",
                args![
                    K_ATTRS,
                    attnum_list(&it.attrs[..n - 1]),
                    K_DEP,
                    it.attrs[n - 1] as i32
                ],
            ));
        }
    }
    Ok(dependencies_serialize(items))
}

/// `pg_dependencies_out`.
pub fn pg_dependencies_out(b: &[u8]) -> String {
    let items = match dependencies_deserialize(b) {
        Ok(i) => i,
        Err(e) => return e.message.render(),
    };
    let parts: Vec<String> = items
        .iter()
        .map(|i| {
            let n = i.attrs.len();
            format!(
                "{{\"attributes\": [{}], \"dependency\": {}, \"degree\": {}}}",
                attnum_list(&i.attrs[..n - 1]),
                i.attrs[n - 1],
                // port/snprintf.c prints %f of non-finite values like float8out
                match i.degree {
                    d if d.is_nan() => "NaN".to_string(),
                    d if d.is_infinite() =>
                        (if d < 0.0 { "-Infinity" } else { "Infinity" }).to_string(),
                    d => format!("{d:.6}"),
                }
            )
        })
        .collect();
    format!("[{}]", parts.join(", "))
}

/// `pg_ndistinct_recv`, `pg_dependencies_recv`, `pg_mcv_list_in/recv`.
pub fn no_input(typname: &'static str) -> PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "cannot accept a value of type %s", typname
    )
}
