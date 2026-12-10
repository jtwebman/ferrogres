//! GIN operator class support functions (extractValue, extractQuery,
//! consistent, comparePartial) of the built-in opclasses:
//! `array_ops` (src/backend/access/gin/ginarrayproc.c), `jsonb_ops` and
//! `jsonb_path_ops` (utils/adt/jsonb_gin.c), `tsvector_ops`
//! (utils/adt/tsginidx.c). Their C signatures pass internal pointers, so
//! they are a trait here rather than `Builtin`s; the compare procs
//! (support 1) are ordinary built-ins.
//!
//! The boolean consistent function is enough: bitmap scans recheck every
//! row (stock's triConsistent only speeds up its ordered scans).
//!
//! ponytail: jsonpath strategies (`@?`, `@@` on jsonb) extract no entries
//! and scan the whole index (stock's extract_jsp_query is not ported);
//! results are right, costs and recheck counts differ.

use crate::array::{Array, Elem};
use crate::tsearch::exec::{EXEC_PHRASE_NO_POS, Ternary, ts_execute_ternary};
use crate::tsearch::tsquery::{Item, OP_AND, OP_NOT, OP_OR, OP_PHRASE, TsQuery};
use crate::tsearch::tsvector::TsVectorRef;
use crate::{Datum, Result, hashfn, jsonb};
use errors::{error, sqlstate};
use std::any::Any;

// searchMode
pub const SEARCH_MODE_DEFAULT: i32 = 0;
pub const SEARCH_MODE_INCLUDE_EMPTY: i32 = 1;
pub const SEARCH_MODE_ALL: i32 = 2;
pub const SEARCH_MODE_EVERYTHING: i32 = 3;

/// What extractQuery returns: the entries to look up (`None` = a NULL
/// key), which of them are partial matches, the search mode, and
/// whatever the consistent function needs besides the check array.
pub struct GinQuery {
    pub entries: Vec<Option<Datum>>,
    pub partial: Vec<bool>,
    pub search_mode: i32,
    pub extra: Box<dyn Any + Send + Sync>,
}

impl GinQuery {
    fn new(entries: Vec<Option<Datum>>, search_mode: i32) -> GinQuery {
        GinQuery {
            partial: vec![false; entries.len()],
            entries,
            search_mode,
            extra: Box::new(()),
        }
    }
}

/// An opclass's support functions 2-4 and 5.
pub trait GinOpclass: Send + Sync {
    /// extractValue: the keys of an indexed value (`None` = NULL key).
    fn extract_value(&self, v: &Datum) -> Result<Vec<Option<Datum>>>;
    /// extractQuery for operator strategy `strategy`.
    fn extract_query(&self, q: &Datum, strategy: u16) -> Result<GinQuery>;
    /// [`extract_query`](Self::extract_query) for opclasses whose
    /// conversions read the session's TimeZone (btree_gin).
    fn extract_query_dt(
        &self,
        q: &Datum,
        strategy: u16,
        dt: &crate::DateTimeConfig,
    ) -> Result<GinQuery> {
        let _ = dt;
        self.extract_query(q, strategy)
    }
    /// consistent: may a row whose keys include exactly the entries with
    /// `check[i]` set match?
    fn consistent(&self, q: &GinQuery, strategy: u16, check: &[bool]) -> Result<bool>;
    /// comparePartial of query entry `i` and index key `key`: 0 match,
    /// < 0 go on, > 0 stop.
    fn compare_partial(&self, q: &GinQuery, i: usize, key: &Datum, strategy: u16) -> Result<i32> {
        let _ = (q, i, key, strategy);
        Ok(1)
    }
}

/// The opclass whose extractValue proc is `prosrc`; `elem` is the key
/// storage for `ginarrayextract`.
pub fn opclass(prosrc: &str, elem: Option<Elem>, enc: &'static str) -> Option<Box<dyn GinOpclass>> {
    Some(match prosrc {
        "ginarrayextract" | "ginarrayextract_2args" => Box::new(ArrayOps { elem: elem? }),
        "gin_extract_jsonb" => Box::new(JsonbOps { enc }),
        "gin_extract_jsonb_path" => Box::new(JsonbPathOps { enc }),
        "gin_extract_tsvector" | "gin_extract_tsvector_2args" => Box::new(TsvectorOps),
        _ => return None,
    })
}

fn bad_strategy(s: u16) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "unrecognized strategy number: %d", s as i32
    )
}

// --- array_ops ---

const OVERLAP: u16 = 1;
const CONTAINS: u16 = 2;
const CONTAINED: u16 = 3;
const EQUAL: u16 = 4;

struct ArrayOps {
    elem: Elem,
}

impl GinOpclass for ArrayOps {
    fn extract_value(&self, v: &Datum) -> Result<Vec<Option<Datum>>> {
        Ok(Array::decode(v.as_bytes(), &self.elem)?.items)
    }
    fn extract_query(&self, q: &Datum, strategy: u16) -> Result<GinQuery> {
        let items = Array::decode(q.as_bytes(), &self.elem)?.items;
        let n = items.len();
        let mode = match strategy {
            OVERLAP => SEARCH_MODE_DEFAULT,
            CONTAINS if n > 0 => SEARCH_MODE_DEFAULT,
            CONTAINS => SEARCH_MODE_ALL,
            CONTAINED => SEARCH_MODE_INCLUDE_EMPTY,
            EQUAL if n > 0 => SEARCH_MODE_DEFAULT,
            EQUAL => SEARCH_MODE_INCLUDE_EMPTY,
            s => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "ginqueryarrayextract: unknown strategy number: %d", s as i32
                ));
            }
        };
        Ok(GinQuery::new(items, mode))
    }
    fn consistent(&self, q: &GinQuery, strategy: u16, check: &[bool]) -> Result<bool> {
        let null = |i: usize| q.entries[i].is_none();
        let n = check.len();
        Ok(match strategy {
            OVERLAP => (0..n).any(|i| check[i] && !null(i)),
            CONTAINS => (0..n).all(|i| check[i] && !null(i)),
            CONTAINED => true,
            EQUAL => check.iter().all(|&c| c),
            s => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "ginarrayconsistent: unknown strategy number: %d", s as i32
                ));
            }
        })
    }
}

// --- jsonb_ops / jsonb_path_ops ---

const JSONB_CONTAINS: u16 = 7;
const JSONB_EXISTS: u16 = 9;
const JSONB_EXISTS_ANY: u16 = 10;
const JSONB_EXISTS_ALL: u16 = 11;
const JSONB_JSONPATH_EXISTS: u16 = 15;
const JSONB_JSONPATH_PREDICATE: u16 = 16;

const JGINFLAG_KEY: u8 = 0x01;
const JGINFLAG_NULL: u8 = 0x02;
const JGINFLAG_BOOL: u8 = 0x03;
const JGINFLAG_NUM: u8 = 0x04;
const JGINFLAG_STR: u8 = 0x05;
const JGINFLAG_HASHED: u8 = 0x10;
const JGIN_MAXLENGTH: usize = 125;

/// The bytes of `s` as the database storing text in `enc` has them.
fn stored<'a>(enc: &str, s: &'a [u8]) -> std::borrow::Cow<'a, [u8]> {
    match crate::mb::to_server(enc, s) {
        Ok(b) => b.into(),
        Err(_) => s.into(),
    }
}

/// `make_text_key` (the length limit and the hash are of the stored bytes).
fn text_key(mut flag: u8, s: &[u8], enc: &str) -> Datum {
    let hashed;
    let s = if stored(enc, s).len() > JGIN_MAXLENGTH {
        hashed = format!("{:08x}", hashfn::hash_bytes(&stored(enc, s)));
        flag |= JGINFLAG_HASHED;
        hashed.as_bytes()
    } else {
        s
    };
    let mut b = Vec::with_capacity(s.len() + 1);
    b.push(flag);
    b.extend_from_slice(s);
    Datum::from_bytes(b)
}

/// `make_scalar_key`.
fn scalar_key(v: &jsonb::Jv, is_key: bool, enc: &str) -> Datum {
    use jsonb::Jv;
    match v {
        Jv::Null => text_key(JGINFLAG_NULL, b"", enc),
        Jv::Bool(b) => text_key(JGINFLAG_BOOL, if *b { b"t" } else { b"f" }, enc),
        Jv::Numeric(n) => text_key(JGINFLAG_NUM, crate::numeric_normalize(n).as_bytes(), enc),
        Jv::String(s) => text_key(
            if is_key { JGINFLAG_KEY } else { JGINFLAG_STR },
            s.as_bytes(),
            enc,
        ),
        // jsonpath datetimes never reach an index
        _ => text_key(JGINFLAG_STR, b"", enc),
    }
}

/// `gin_extract_jsonb`.
fn jsonb_ops_keys(d: &Datum, enc: &str) -> Result<Vec<Option<Datum>>> {
    use jsonb::Jv;
    let v = jsonb::from_datum(d)?;
    let mut out = Vec::new();
    let mut stack: Vec<&Jv> = Vec::new();
    match &v {
        Jv::Array(_) | Jv::Object(_) => stack.push(&v),
        s => out.push(Some(scalar_key(s, matches!(s, Jv::String(_)), enc))),
    }
    while let Some(c) = stack.pop() {
        match c {
            Jv::Array(a) => {
                for e in a.iter().rev() {
                    if e.is_scalar() {
                        out.push(Some(scalar_key(e, matches!(e, Jv::String(_)), enc)));
                    } else {
                        stack.push(e);
                    }
                }
            }
            Jv::Object(p) => {
                for (k, val) in p {
                    out.push(Some(text_key(JGINFLAG_KEY, k.as_bytes(), enc)));
                    if val.is_scalar() {
                        out.push(Some(scalar_key(val, false, enc)));
                    } else {
                        stack.push(val);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// `gin_extract_jsonb_path`: a hash of each path to a scalar.
fn jsonb_path_keys(d: &Datum, enc: &str) -> Result<Vec<Option<Datum>>> {
    use jsonb::Jv;
    let v = jsonb::from_datum(d)?;
    let mut out = Vec::new();
    // (container, hash its entries start from)
    let mut stack: Vec<(&Jv, u32)> = Vec::new();
    let raw;
    let root = if v.is_scalar() {
        raw = Jv::Array(vec![v.clone()]);
        &raw
    } else {
        &v
    };
    stack.push((root, 0));
    while let Some((c, base)) = stack.pop() {
        match c {
            Jv::Array(a) => {
                for e in a {
                    if e.is_scalar() {
                        let mut h = base;
                        jsonb::hash_scalar_enc(e, &mut h, enc);
                        out.push(Some(Datum::from_i32(h as i32)));
                    } else {
                        stack.push((e, base));
                    }
                }
            }
            Jv::Object(p) => {
                for (k, val) in p {
                    let mut h = base;
                    jsonb::hash_scalar_enc(&Jv::String(k.clone()), &mut h, enc);
                    if val.is_scalar() {
                        jsonb::hash_scalar_enc(val, &mut h, enc);
                        out.push(Some(Datum::from_i32(h as i32)));
                    } else {
                        stack.push((val, h));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

struct JsonbOps {
    enc: &'static str,
}

impl GinOpclass for JsonbOps {
    fn extract_value(&self, v: &Datum) -> Result<Vec<Option<Datum>>> {
        jsonb_ops_keys(v, self.enc)
    }
    fn extract_query(&self, q: &Datum, strategy: u16) -> Result<GinQuery> {
        Ok(match strategy {
            JSONB_CONTAINS => {
                let e = jsonb_ops_keys(q, self.enc)?;
                let mode = if e.is_empty() {
                    SEARCH_MODE_ALL
                } else {
                    SEARCH_MODE_DEFAULT
                };
                GinQuery::new(e, mode)
            }
            JSONB_EXISTS => GinQuery::new(
                vec![Some(text_key(JGINFLAG_KEY, q.as_bytes(), self.enc))],
                SEARCH_MODE_DEFAULT,
            ),
            JSONB_EXISTS_ANY | JSONB_EXISTS_ALL => {
                let text = crate::array::elem_ops(crate::typoid::TEXT).unwrap().elem;
                let e: Vec<Option<Datum>> = Array::decode(q.as_bytes(), &text)?
                    .items
                    .into_iter()
                    .flatten()
                    .map(|k| Some(text_key(JGINFLAG_KEY, k.as_bytes(), self.enc)))
                    .collect();
                let mode = if e.is_empty() && strategy == JSONB_EXISTS_ALL {
                    SEARCH_MODE_ALL
                } else {
                    SEARCH_MODE_DEFAULT
                };
                GinQuery::new(e, mode)
            }
            JSONB_JSONPATH_EXISTS | JSONB_JSONPATH_PREDICATE => {
                GinQuery::new(Vec::new(), SEARCH_MODE_ALL)
            }
            s => return Err(bad_strategy(s)),
        })
    }
    fn consistent(&self, _q: &GinQuery, strategy: u16, check: &[bool]) -> Result<bool> {
        Ok(match strategy {
            JSONB_CONTAINS | JSONB_EXISTS_ALL => check.iter().all(|&c| c),
            JSONB_EXISTS | JSONB_EXISTS_ANY => true,
            JSONB_JSONPATH_EXISTS | JSONB_JSONPATH_PREDICATE => true,
            s => return Err(bad_strategy(s)),
        })
    }
}

struct JsonbPathOps {
    enc: &'static str,
}

impl GinOpclass for JsonbPathOps {
    fn extract_value(&self, v: &Datum) -> Result<Vec<Option<Datum>>> {
        jsonb_path_keys(v, self.enc)
    }
    fn extract_query(&self, q: &Datum, strategy: u16) -> Result<GinQuery> {
        Ok(match strategy {
            JSONB_CONTAINS => {
                let e = jsonb_path_keys(q, self.enc)?;
                let mode = if e.is_empty() {
                    SEARCH_MODE_ALL
                } else {
                    SEARCH_MODE_DEFAULT
                };
                GinQuery::new(e, mode)
            }
            JSONB_JSONPATH_EXISTS | JSONB_JSONPATH_PREDICATE => {
                GinQuery::new(Vec::new(), SEARCH_MODE_ALL)
            }
            s => return Err(bad_strategy(s)),
        })
    }
    fn consistent(&self, _q: &GinQuery, strategy: u16, check: &[bool]) -> Result<bool> {
        Ok(match strategy {
            JSONB_CONTAINS => check.iter().all(|&c| c),
            JSONB_JSONPATH_EXISTS | JSONB_JSONPATH_PREDICATE => true,
            s => return Err(bad_strategy(s)),
        })
    }
}

// --- tsvector_ops ---

struct TsvectorOps;

/// The decoded query and, per item, its entry number.
struct TsExtra {
    query: TsQuery,
    map: Vec<usize>,
}

/// `tsquery_requires_match`.
fn requires_match(items: &[Item], i: usize) -> bool {
    match items[i] {
        Item::Opr(o) => match o.oper {
            OP_NOT => false,
            OP_AND | OP_PHRASE => {
                requires_match(items, i + o.left as usize) || requires_match(items, i + 1)
            }
            OP_OR => requires_match(items, i + o.left as usize) && requires_match(items, i + 1),
            _ => false,
        },
        _ => true,
    }
}

impl GinOpclass for TsvectorOps {
    fn extract_value(&self, v: &Datum) -> Result<Vec<Option<Datum>>> {
        let tv = TsVectorRef::new(v.as_bytes());
        Ok((0..tv.size())
            .map(|i| Some(Datum::from_bytes(tv.lexeme(i))))
            .collect())
    }
    fn extract_query(&self, q: &Datum, _strategy: u16) -> Result<GinQuery> {
        let query = TsQuery::from_bytes(q.as_bytes());
        if query.size() == 0 {
            return Ok(GinQuery::new(Vec::new(), SEARCH_MODE_DEFAULT));
        }
        let mode = if requires_match(&query.items, 0) {
            SEARCH_MODE_DEFAULT
        } else {
            SEARCH_MODE_ALL
        };
        let mut entries = Vec::new();
        let mut partial = Vec::new();
        let mut map = vec![0; query.size()];
        for (i, it) in query.items.iter().enumerate() {
            if let Item::Val(o) = it {
                map[i] = entries.len();
                entries.push(Some(Datum::from_bytes(query.word(o))));
                partial.push(o.prefix);
            }
        }
        Ok(GinQuery {
            entries,
            partial,
            search_mode: mode,
            extra: Box::new(TsExtra { query, map }),
        })
    }
    fn consistent(&self, q: &GinQuery, _strategy: u16, check: &[bool]) -> Result<bool> {
        let Some(x) = q.extra.downcast_ref::<TsExtra>() else {
            return Ok(false);
        };
        // checkcondition_gin: weights and positions need the recheck
        let mut chk = |i: usize, o: &crate::tsearch::tsquery::Operand, d: Option<&mut _>| {
            if !check[x.map[i]] {
                Ternary::No
            } else if o.weight != 0 || d.is_some() {
                Ternary::Maybe
            } else {
                Ternary::Yes
            }
        };
        Ok(ts_execute_ternary(&x.query.items, EXEC_PHRASE_NO_POS, &mut chk) != Ternary::No)
    }
    fn compare_partial(&self, q: &GinQuery, i: usize, key: &Datum, _strategy: u16) -> Result<i32> {
        // gin_cmp_prefix
        let a = q.entries[i].as_ref().map_or(&[][..], |d| d.as_bytes());
        let cmp = crate::tsearch::ts_compare_string(a, key.as_bytes(), true);
        Ok(if cmp < 0 { 1 } else { cmp })
    }
}
