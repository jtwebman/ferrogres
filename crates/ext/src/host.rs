//! For the server, not extensions: the API's types to and from the
//! server's. Datums share their bytes; a server error keeps the original,
//! so it converts back unchanged.

use crate::{
    Arg, CaseMode, Column, Datum, Error, Level, Msg, Oid, Record, Repr, SqlState, array::Elem,
};
use errors::{PgError, Severity};
use std::any::Any;
use std::sync::Arc;

/// A [`Record`] whose descriptor `desc` the host gets back in
/// [`Cx::form`](crate::Cx::form) ([`record_desc`]).
pub fn record(
    typid: Oid,
    columns: Vec<Column>,
    values: Vec<Option<Datum>>,
    desc: Arc<dyn Any + Send + Sync>,
) -> Record {
    Record {
        typid,
        columns,
        values,
        host: desc,
    }
}

/// The descriptor passed to [`record`].
pub fn record_desc<T: 'static>(r: &Record) -> Option<&T> {
    r.host.downcast_ref()
}

/// [`host_datum`] of each value, NULLs kept.
pub fn host_opt_datums(a: Vec<Option<Datum>>) -> Vec<Option<types::Datum>> {
    a.into_iter().map(|d| d.map(host_datum)).collect()
}

/// A server datum as the API's.
pub fn datum(d: &types::Datum) -> Datum {
    match d.as_arc() {
        Some(b) => Datum::from_bytes(b.clone()),
        None => Datum::from_word(d.word()),
    }
}

/// The server's datum for an API one.
pub fn host_datum(d: Datum) -> types::Datum {
    match d.0 {
        Repr::Word(w) => types::Datum::ByVal(w),
        Repr::Bytes(b) => types::Datum::ByRef(b),
    }
}

/// [`datum`] of each argument.
pub fn datums(a: &[types::Datum]) -> Vec<Datum> {
    a.iter().map(datum).collect()
}

/// [`datum`] of each argument, NULLs kept.
pub fn opt_datums(a: &[Option<types::Datum>]) -> Vec<Option<Datum>> {
    a.iter().map(|d| d.as_ref().map(datum)).collect()
}

/// A server error as the API's.
pub fn error(e: PgError) -> Error {
    Error {
        level: match e.severity {
            Severity::Error | Severity::Panic => Level::Error,
            Severity::Fatal => Level::Fatal,
            Severity::Warning => Level::Warning,
            Severity::Info => Level::Info,
            Severity::Log => Level::Log,
            Severity::Debug1 => Level::Debug1,
            Severity::Debug2 => Level::Debug2,
            Severity::Debug3 => Level::Debug3,
            Severity::Debug4 => Level::Debug4,
            Severity::Debug5 => Level::Debug5,
            _ => Level::Notice,
        },
        code: SqlState(e.code.0),
        message: msg(&e.message),
        detail: e.detail.as_ref().map(msg),
        hint: e.hint.as_ref().map(msg),
        context: Vec::new(),
        position: e.position,
        internal_position: e.internal_position,
        internal_query: e.internal_query.clone(),
        host: Some(Arc::new(e)),
    }
}

fn msg(m: &errors::Msg) -> Msg {
    let args = (m.args.iter())
        .filter_map(|a| {
            Some(match a {
                errors::Arg::Str(s) => Arg::Str(s.clone()),
                errors::Arg::Int(v) => Arg::Int(*v),
                errors::Arg::UInt(v) => Arg::UInt(*v),
                errors::Arg::Float(v) => Arg::Float(*v),
                errors::Arg::Msg(m) => Arg::Str(m.render()),
                errors::Arg::Plural(..) => return None,
            })
        })
        .collect();
    Msg { id: m.id, args }
}

/// The server's error for an API one.
pub fn host_error(e: Error) -> PgError {
    let context = e.context.clone();
    let pos = (e.position, e.internal_position, e.internal_query.clone());
    let mut p = host_error_only(e);
    (p.position, p.internal_position, p.internal_query) = pos;
    for m in context {
        let m = host_msg(m);
        p.context = Some(match p.context.take() {
            None => m,
            Some(old) => errors::Msg {
                id: "%s\n%s",
                args: vec![errors::Arg::Msg(old), errors::Arg::Msg(m)],
            },
        });
    }
    p
}

fn host_error_only(e: Error) -> PgError {
    if let Some(h) = e.host.and_then(|h| h.downcast::<PgError>().ok()) {
        return Arc::try_unwrap(h).unwrap_or_else(|h| (*h).clone());
    }
    let severity = match e.level {
        Level::Debug5 => Severity::Debug5,
        Level::Debug4 => Severity::Debug4,
        Level::Debug3 => Severity::Debug3,
        Level::Debug2 => Severity::Debug2,
        Level::Debug1 => Severity::Debug1,
        Level::Log => Severity::Log,
        Level::Info => Severity::Info,
        Level::Notice => Severity::Notice,
        Level::Warning => Severity::Warning,
        Level::Error => Severity::Error,
        Level::Fatal => Severity::Fatal,
    };
    let mut p = PgError::new(
        severity,
        errors::SqlState(e.code.0),
        e.message.id,
        host_args(e.message.args),
    );
    p.detail = e.detail.map(host_msg);
    p.hint = e.hint.map(host_msg);
    p
}

pub(crate) fn render(m: &Msg) -> String {
    host_msg(m.clone()).render()
}

pub fn host_msg(m: Msg) -> errors::Msg {
    errors::Msg {
        id: m.id,
        args: host_args(m.args),
    }
}

fn host_args(a: Vec<Arg>) -> Vec<errors::Arg> {
    (a.into_iter())
        .map(|a| match a {
            Arg::Str(s) => errors::Arg::Str(s),
            Arg::Int(v) => errors::Arg::Int(v),
            Arg::UInt(v) => errors::Arg::UInt(v),
            Arg::Float(v) => errors::Arg::Float(v),
        })
        .collect()
}

/// A server result as the API's.
pub fn result<T>(r: errors::Result<T>) -> crate::Result<T> {
    r.map_err(error)
}

/// An API result as the server's.
pub fn host_result<T>(r: crate::Result<T>) -> errors::Result<T> {
    r.map_err(host_error)
}

pub fn case_mode(m: types::CaseMode) -> CaseMode {
    CaseMode::from_u8(m as u8)
}

pub(crate) fn host_case_mode(m: CaseMode) -> types::CaseMode {
    types::CaseMode::from_u8(m as u8)
}

pub(crate) fn elem(e: &Elem) -> types::array::Elem {
    types::array::Elem {
        typ: e.typ,
        len: e.len,
        byval: e.byval,
        align: e.align,
        delim: e.delim,
    }
}

/// The server's dictionary option for an API one.
pub(crate) fn def_elem(d: &crate::tsearch::DefElem) -> types::tsearch::dict::DefElem {
    use crate::tsearch::DefArg as A;
    use types::tsearch::dict::DefArg as H;
    types::tsearch::dict::DefElem {
        name: d.name.clone(),
        arg: d.arg.clone().map(|a| match a {
            A::Str(s) => H::Str(s),
            A::Int(i) => H::Int(i),
            A::Float(s) => H::Float(s),
            A::Bool(b) => H::Bool(b),
        }),
    }
}

fn api_def_elem(d: &types::tsearch::dict::DefElem) -> crate::tsearch::DefElem {
    use crate::tsearch::DefArg as A;
    use types::tsearch::dict::DefArg as H;
    crate::tsearch::DefElem {
        name: d.name.clone(),
        arg: d.arg.clone().map(|a| match a {
            H::Str(s) => A::Str(s),
            H::Int(i) => A::Int(i),
            H::Float(s) => A::Float(s),
            H::Bool(b) => A::Bool(b),
        }),
    }
}

/// A text search template's init function as the server calls it.
pub fn ts_init(f: crate::tsearch::TemplateInit) -> types::tsearch::dict::ExtInitFn {
    Arc::new(move |opts, env| {
        let opts: Vec<_> = opts.iter().map(api_def_elem).collect();
        let d = host_result(f(&opts, &crate::tsearch::DictEnv(env)))?;
        Ok(Box::new(HostDict(d)) as Box<dyn types::tsearch::dict::TemplateDict>)
    })
}

struct HostDict(Box<dyn crate::tsearch::TemplateDict>);

impl types::tsearch::dict::TemplateDict for HostDict {
    fn lexize(&self, word: &[u8]) -> errors::Result<Option<Vec<types::tsearch::dict::TsLexeme>>> {
        let l = host_result(self.0.lexize(word))?;
        Ok(l.map(|v| {
            (v.into_iter())
                .map(|l| types::tsearch::dict::TsLexeme {
                    nvariant: l.nvariant,
                    flags: l.flags,
                    lexeme: l.lexeme,
                })
                .collect()
        }))
    }
}

/// The session's date/time settings as the API's.
pub fn datetime_config(c: &types::DateTimeConfig) -> crate::datetime::Config {
    crate::datetime::Config(c.clone())
}

/// A kept plan whose host state is `host` ([`plan_host`]); the host
/// fills in what it is (kind `Select`, no tag, not simple so far).
pub fn plan(
    types: Vec<Oid>,
    columns: Option<Vec<Column>>,
    host: std::rc::Rc<dyn Any>,
) -> crate::lang::Plan {
    crate::lang::plan(types, columns, host)
}

/// The host state passed to [`plan`].
pub fn plan_host(p: &crate::lang::Plan) -> &std::rc::Rc<dyn Any> {
    crate::lang::plan_host(p)
}

/// The handle of the subtransaction at nesting `level` (1: the call's first).
pub fn subxact(level: u32) -> crate::lang::SubXact {
    crate::lang::subxact(level)
}

/// The level passed to [`subxact`].
pub fn subxact_level(s: crate::lang::SubXact) -> u32 {
    crate::lang::subxact_level(s)
}

/// The handle of a pushed [`ErrorContext`](crate::lang::ErrorContext):
/// the stack's depth before the push.
pub fn error_context(depth: usize) -> crate::lang::ErrorContext {
    crate::lang::error_context(depth)
}

/// The depth passed to [`error_context`].
pub fn error_context_depth(c: crate::lang::ErrorContext) -> usize {
    crate::lang::error_context_depth(c)
}
