//! The sequence functions of sequence.c: `nextval`, `currval`, `lastval`,
//! `setval`, `pg_sequence_parameters`, `pg_sequence_last_value`,
//! `pg_get_sequence_data`, and ruleutils.c `pg_get_serial_sequence`.
//! Looked up by `pg_proc.prosrc` from [`super::funcs::native`].
//!
//! The page changes are not transactional (see `storage::sequence`); what
//! `currval` and `lastval` return lives in the session ([`SeqState`]).
//!
//! Not here: hot standby errors, parallel mode.

use super::funcs::{FnCx, Native, Rows};
use super::typeio::{self, Env, IoCx, oid};
use catalog::{ACL_SELECT, ACL_UPDATE, ACL_USAGE, MaskHow, SeqForm};
use errors::{Result, error, sqlstate};
use std::collections::HashMap;
use storage::sequence::{self, SeqData};
use storage::{Oid, RelFileLocator};
use types::Datum;

/// `SEQ_LOG_VALS`: values fetched beyond the cache so that logging is
/// needed only every 32nd time.
const SEQ_LOG_VALS: i64 = 32;

/// `SeqTableData`.
#[derive(Clone, Copy, Default)]
struct Elm {
    filenumber: Oid,
    last_valid: bool,
    /// Last value returned by nextval in this session.
    last: i64,
    /// Last value fetched from the sequence (cached ones are in
    /// `last..cached`).
    cached: i64,
    increment: i64,
}

/// The session's `seqhashtab` and `last_used_seq`.
#[derive(Default)]
pub struct SeqState {
    elms: HashMap<Oid, Elm>,
    last_used: Option<Oid>,
}

impl SeqState {
    /// `elm->cached = elm->last` for a sequence ALTER SEQUENCE or RESTART
    /// changed.
    pub fn forget_cached(&mut self, relid: Oid) {
        if let Some(e) = self.elms.get_mut(&relid) {
            e.cached = e.last;
        }
    }
}

/// An open sequence (`init_sequence`).
struct Seq<'a> {
    env: Env<'a>,
    relid: Oid,
    name: String,
    loc: RelFileLocator,
    temp: bool,
}

fn env<'a>(io: &IoCx<'a>) -> Result<Env<'a>> {
    io.env.ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "function needs a session but has none"
        )
    })
}

/// `sequence_open` + `init_sequence`.
fn init_sequence<'a>(io: &IoCx<'a>, relid: Oid) -> Result<Seq<'a>> {
    let env = env(io)?;
    let cat = io.cat;
    let rel = cat.rel(relid).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "could not open relation with OID %u", relid
        )
    })?;
    if rel.relkind != b'S' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not a sequence", &rel.relname
        ));
    }
    // matches sequence.c lock_and_open_sequence: RowExclusiveLock until
    // the transaction ends, so ALTER SEQUENCE waits for us and we for it
    if rel.relpersistence == b't' {
        env.xact.note_temp_access();
    }
    env.xact
        .lock_relation(cat.db.oid, relid, storage::lmgr::ROW_EXCLUSIVE)?;
    let loc = cat.locator(env.xact.cluster(), relid)?;
    let mut st = env.session.seqs.borrow_mut();
    let e = st.elms.entry(relid).or_default();
    if e.filenumber != rel.relfilenode {
        e.filenumber = rel.relfilenode;
        e.cached = e.last;
    }
    Ok(Seq {
        env,
        relid,
        name: rel.relname.clone(),
        loc,
        temp: rel.relpersistence == b't',
    })
}

impl Seq<'_> {
    fn denied(&self) -> errors::PgError {
        error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied for sequence %s", &self.name
        )
    }

    fn check(&self, io: &IoCx, mode: u64) -> Result<()> {
        let m = io
            .cat
            .pg_class_aclmask(self.relid, self.env.role, mode, MaskHow::Any);
        if m == 0 { Err(self.denied()) } else { Ok(()) }
    }

    /// `PreventCommandIfReadOnly`: only temp sequences may change.
    fn prevent_read_only(&self, what: &'static str) -> Result<()> {
        if self.env.read_only && !self.temp {
            return Err(error!(
                sqlstate::READ_ONLY_SQL_TRANSACTION,
                "cannot execute %s in a read-only transaction", what
            ));
        }
        Ok(())
    }

    fn form(&self, io: &IoCx) -> Result<SeqForm> {
        io.cat
            .sequence_form(self.env.xact, self.relid)?
            .ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for sequence %u", self.relid
                )
            })
    }

    fn elm<R>(&self, f: impl FnOnce(&mut Elm) -> R) -> R {
        f(self
            .env
            .session
            .seqs
            .borrow_mut()
            .elms
            .get_mut(&self.relid)
            .expect("init_sequence made it"))
    }
}

/// `nextval_internal`.
pub fn nextval_internal(io: &IoCx, relid: Oid, check_permissions: bool) -> Result<i64> {
    let s = init_sequence(io, relid)?;
    if check_permissions {
        s.check(io, ACL_USAGE | ACL_UPDATE)?;
    }
    s.prevent_read_only("nextval()")?;
    let cached = s.elm(|e| {
        if e.last != e.cached {
            debug_assert!(e.last_valid && e.increment != 0);
            e.last = e.last.wrapping_add(e.increment);
            Some(e.last)
        } else {
            None
        }
    });
    if let Some(v) = cached {
        s.env.session.seqs.borrow_mut().last_used = Some(relid);
        return Ok(v);
    }
    let f = s.form(io)?;
    let (incby, maxv, minv, cache, cycle) =
        (f.seqincrement, f.seqmax, f.seqmin, f.seqcache, f.seqcycle);
    let mut result = 0;
    sequence::update(s.env.xact, s.loc, |seq, before_redo| {
        let mut next = seq.last_value;
        result = next;
        let mut last = next;
        let mut fetch = cache;
        let mut log = seq.log_cnt;
        let mut rescnt = 0i64;
        let mut logit = false;
        if !seq.is_called {
            rescnt += 1; // return last_value if not is_called
            fetch -= 1;
        }
        // Decide whether we should emit a WAL log record: forced to satisfy
        // local demand for values, or the first nextval after a checkpoint
        // (replay from the checkpoint must advance past the logged values).
        if log < fetch || !seq.is_called || before_redo {
            log = fetch + SEQ_LOG_VALS;
            fetch = log;
            logit = true;
        }
        while fetch > 0 {
            if incby > 0 {
                if (maxv >= 0 && next > maxv.wrapping_sub(incby))
                    || (maxv < 0 && next.wrapping_add(incby) > maxv)
                {
                    if rescnt > 0 {
                        break;
                    }
                    if !cycle {
                        return Err(error!(
                            sqlstate::SEQUENCE_GENERATOR_LIMIT_EXCEEDED,
                            "nextval: reached maximum value of sequence \"%s\" (%lld)",
                            &s.name,
                            maxv
                        ));
                    }
                    next = minv;
                } else {
                    next = next.wrapping_add(incby);
                }
            } else if (minv < 0 && next < minv.wrapping_sub(incby))
                || (minv >= 0 && next.wrapping_add(incby) < minv)
            {
                if rescnt > 0 {
                    break;
                }
                if !cycle {
                    return Err(error!(
                        sqlstate::SEQUENCE_GENERATOR_LIMIT_EXCEEDED,
                        "nextval: reached minimum value of sequence \"%s\" (%lld)", &s.name, minv
                    ));
                }
                next = maxv;
            } else {
                next = next.wrapping_add(incby);
            }
            fetch -= 1;
            if rescnt < cache {
                log -= 1;
                rescnt += 1;
                last = next;
                if rescnt == 1 {
                    result = next;
                }
            }
        }
        log -= fetch; // adjust for any unfetched numbers
        s.elm(|e| {
            e.increment = incby;
            e.last = result;
            e.cached = last;
            e.last_valid = true;
        });
        s.env.session.seqs.borrow_mut().last_used = Some(relid);
        // The record has the state after `log` more fetches, so the next
        // that many fetches need none (lost in a crash).
        Ok(sequence::SeqChange {
            data: SeqData {
                last_value: last,
                log_cnt: log,
                is_called: true,
            },
            log: logit.then_some(SeqData {
                last_value: next,
                log_cnt: 0,
                is_called: true,
            }),
        })
    })?;
    Ok(result)
}

fn regclass_arg(a: &[Option<Datum>]) -> Oid {
    a[0].as_ref().unwrap().as_oid()
}

fn int8(v: i64) -> Result<Option<Datum>> {
    Ok(Some(Datum::from_i64(v)))
}

fn currval(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let s = init_sequence(cx.io, regclass_arg(a))?;
    s.check(cx.io, ACL_SELECT | ACL_USAGE)?;
    let (valid, last) = s.elm(|e| (e.last_valid, e.last));
    if !valid {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "currval of sequence \"%s\" is not yet defined in this session", &s.name
        ));
    }
    int8(last)
}

fn lastval(cx: &FnCx, _: &[Option<Datum>]) -> Result<Option<Datum>> {
    let undefined = || {
        error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "lastval is not yet defined in this session"
        )
    };
    let e = env(cx.io)?;
    let relid = e.session.seqs.borrow().last_used.ok_or_else(undefined)?;
    // Someone may have dropped the sequence since the last nextval()
    if cx.io.cat.rel(relid).is_none() {
        return Err(undefined());
    }
    let s = init_sequence(cx.io, relid)?;
    s.check(cx.io, ACL_SELECT | ACL_USAGE)?;
    int8(s.elm(|e| e.last))
}

/// `SetSequence`.
fn set_sequence(cx: &FnCx, relid: Oid, next: i64, iscalled: bool) -> Result<()> {
    let s = init_sequence(cx.io, relid)?;
    s.check(cx.io, ACL_UPDATE)?;
    let f = s.form(cx.io)?;
    s.prevent_read_only("setval()")?;
    if next < f.seqmin || next > f.seqmax {
        return Err(error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "setval: value %lld is out of bounds for sequence \"%s\" (%lld..%lld)",
            next,
            &s.name,
            f.seqmin,
            f.seqmax
        ));
    }
    s.elm(|e| {
        if iscalled {
            e.last = next;
            e.last_valid = true;
        }
        e.cached = e.last;
    });
    let d = SeqData {
        last_value: next,
        log_cnt: 0,
        is_called: iscalled,
    };
    sequence::update(s.env.xact, s.loc, |_, _| {
        Ok(sequence::SeqChange {
            data: d,
            log: Some(d),
        })
    })
}

fn setval(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let next = a[1].as_ref().unwrap().as_i64();
    let called = a.get(2).is_none_or(|d| d.as_ref().unwrap().as_bool());
    set_sequence(cx, regclass_arg(a), next, called)?;
    int8(next)
}

/// `pg_sequence_parameters`: one row of seven columns.
fn sequence_parameters(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let relid = regclass_arg(a);
    let cat = cx.io.cat;
    let e = env(cx.io)?;
    if cat.pg_class_aclmask(
        relid,
        e.role,
        ACL_SELECT | ACL_UPDATE | ACL_USAGE,
        MaskHow::Any,
    ) == 0
    {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied for sequence %s",
            cat.rel(relid).map_or("", |r| r.relname.as_str())
        ));
    }
    let f = cat.sequence_form(e.xact, relid)?.ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for sequence %u", relid
        )
    })?;
    let row = vec![
        Some(Datum::from_i64(f.seqstart)),
        Some(Datum::from_i64(f.seqmin)),
        Some(Datum::from_i64(f.seqmax)),
        Some(Datum::from_i64(f.seqincrement)),
        Some(Datum::from_bool(f.seqcycle)),
        Some(Datum::from_i64(f.seqcache)),
        Some(Datum::from_oid(f.seqtypid)),
    ];
    Ok(Box::new(std::iter::once(Ok(row))))
}

/// `pg_sequence_last_value`: NULL until nextval or setval(.., true).
fn sequence_last_value(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let s = init_sequence(cx.io, regclass_arg(a))?;
    let ok = cx
        .io
        .cat
        .pg_class_aclmask(s.relid, s.env.role, ACL_SELECT | ACL_USAGE, MaskHow::Any)
        != 0;
    // an unlogged sequence has no data on a standby
    let unlogged = cx
        .io
        .cat
        .rel(s.relid)
        .is_some_and(|r| r.relpersistence == b'u');
    if !ok || unlogged && s.env.xact.cluster().in_recovery() {
        return Ok(None);
    }
    let d = sequence::read(s.env.xact.cluster(), s.loc)?;
    Ok(d.is_called.then(|| Datum::from_i64(d.last_value)))
}

/// `pg_get_sequence_data`: (last_value, is_called, page_lsn), all NULL if
/// the caller can't see the sequence or it was dropped while this waited
/// for its lock (`try_relation_open`).
fn get_sequence_data(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let relid = regclass_arg(a);
    let cat = cx.io.cat;
    let e = env(cx.io)?;
    let row = match cat.rel(relid) {
        Some(r)
            if r.relkind == b'S'
                && cat.pg_class_aclmask(relid, e.role, ACL_SELECT, MaskHow::Any) != 0
                && !(r.relpersistence == b't'
                    && e.session.temp_namespace(e.xact) != Some(r.relnamespace)) =>
        {
            e.xact
                .lock_relation(cat.db.oid, relid, storage::lmgr::ACCESS_SHARE)?;
            if (e.session.accepted_catalog(cat)).is_some_and(|c| c.rel(relid).is_none()) {
                return Ok(Box::new(std::iter::once(Ok(vec![None, None, None]))));
            }
            let d = sequence::read(e.xact.cluster(), cat.locator(e.xact.cluster(), relid)?)?;
            vec![
                Some(Datum::from_i64(d.last_value)),
                Some(Datum::from_bool(d.is_called)),
                Some(Datum::from_i64(0)),
            ]
        }
        _ => vec![None, None, None],
    };
    Ok(Box::new(std::iter::once(Ok(row))))
}

/// `pg_get_serial_sequence(table text, column text)`.
fn get_serial_sequence(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let text =
        |d: &Option<Datum>| String::from_utf8_lossy(d.as_ref().unwrap().as_bytes()).into_owned();
    let (table, column) = (text(&a[0]), text(&a[1]));
    let cat = cx.io.cat;
    let e = env(cx.io)?;
    let relid = typeio::input(cx.io, oid::REGCLASS, &table, -1)?.as_oid();
    let Some(att) = cat
        .attribute_by_name(relid, &column)
        .filter(|a| a.attnum > 0)
    else {
        let name = table.rsplit('.').next().unwrap_or(&table);
        return Err(error!(
            sqlstate::UNDEFINED_COLUMN,
            "column \"%s\" of relation \"%s\" does not exist", &column, name
        ));
    };
    let seqs = cat.owned_sequences(e.xact, relid, att.attnum as i32)?;
    let Some(&(seq, _)) = seqs.first() else {
        return Ok(None);
    };
    let r = cat.rel(seq).unwrap();
    let nsp = cat
        .namespace(r.relnamespace)
        .map_or("", |n| n.nspname.as_str());
    let q = |s| guc::quote_identifier(s, false);
    Ok(Some(Datum::from_bytes(
        format!("{}.{}", q(nsp), q(&r.relname)).as_bytes(),
    )))
}

/// `text_regclass`: a relation named by text (not an OID).
fn text_regclass(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let s = String::from_utf8_lossy(a[0].as_ref().unwrap().as_bytes()).into_owned();
    // textToQualifiedNameList + RangeVarGetRelid(missing_ok = false): a
    // missing schema is its own error, unlike regclassin's.
    let names = typeio::qualified_name_list(&s, cx.io.cat.encoding())?;
    let (cat, schema, rel) = match names.as_slice() {
        [r] => (None, None, r),
        [s, r] => (None, Some(s.as_str()), r),
        [c, s, r] => (Some(c.as_str()), Some(s.as_str()), r),
        _ => {
            return Err(errors::error!(
                errors::sqlstate::SYNTAX_ERROR,
                "improper relation name (too many dotted names): %s",
                names.join(".")
            ));
        }
    };
    let now = cx.io.current_catalog();
    let relid = now
        .as_deref()
        .unwrap_or(cx.io.cat)
        .range_var_get_relid(cx.io.sp, cat, schema, rel, false)?;
    Ok(relid.map(Datum::from_oid))
}

/// `format_type(oid, typmod)` (format_type.c), which the sequence views use.
fn format_type(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let Some(t) = &a[0] else { return Ok(None) };
    let typid = t.as_oid();
    let acx = crate::analyze::Cx {
        cat: cx.io.cat,
        sp: cx.io.sp,
        sql: "",
        dt: cx.io.dt,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let s = if typid == 0 {
        "-".to_string()
    } else if cx.io.cat.typ(typid).is_none() {
        "???".to_string()
    } else {
        let typmod = a[1].as_ref().map_or(-1, |d| d.as_i32());
        if typid == types::typoid::BPCHAR && a[1].is_none() {
            // no typmod given at all: plain "character"
            "character".to_string()
        } else if typid == 1560 && typmod < 0 && a[1].is_some() {
            // bit with a given typmod of -1 is not BIT (= BIT(1)): quoted
            "\"bit\"".to_string()
        } else {
            crate::analyze::format_type_with_typemod(&acx, typid, typmod)
        }
    };
    Ok(Some(Datum::from_bytes(s.as_bytes())))
}

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::*;
    Some(match prosrc {
        "format_type" => Scalar(format_type),
        // (sequence.sql compares `page_lsn` with it)
        "pg_current_wal_lsn" => Scalar(|cx, _| {
            super::walfuncs::check_not_recovery(env(cx.io)?.xact.cluster())?;
            let lsn = env(cx.io)?.xact.cluster().end_lsn()?;
            Ok(Some(Datum::from_i64(lsn as i64)))
        }),
        "pg_is_other_temp_schema" => Scalar(|cx, a| {
            let e = env(cx.io)?;
            let nsp = a[0].as_ref().unwrap().as_oid();
            Ok(Some(Datum::from_bool(
                cx.io.cat.temp_backend(nsp).is_some()
                    && e.session.temp_namespace(e.xact) != Some(nsp),
            )))
        }),
        "text_regclass" => Scalar(text_regclass),
        "nextval_oid" => Scalar(|cx, a| int8(nextval_internal(cx.io, regclass_arg(a), true)?)),
        "currval_oid" => Scalar(currval),
        "lastval" => Scalar(lastval),
        "setval_oid" | "setval3_oid" => Scalar(setval),
        "pg_sequence_parameters" => Set(sequence_parameters),
        "pg_sequence_last_value" => Scalar(sequence_last_value),
        "pg_get_sequence_data" => Set(get_sequence_data),
        "pg_get_serial_sequence" => Scalar(get_serial_sequence),
        _ => return None,
    })
}
