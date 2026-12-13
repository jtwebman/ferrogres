//! The logical replication output plugin (replication/pgoutput/pgoutput.c,
//! the writing half of replication/logical/proto.c): publications'
//! changes in the binary logical replication protocol, versions 1-4.

use ext::decoding::{
    Change, Decoder, Options, OutputPlugin, Published, Relation, Txn, Value, Writer,
};
use ext::{Cx, Function, Library, Oid, Registry, Result, error, sqlstate};
use std::collections::{HashMap, HashSet};

pub const LIBRARY: Library = Library {
    name: "pgoutput",
    register: |r: &mut Registry| {
        r.add("_PG_output_plugin_init", Function::OutputPlugin(&PgOutput));
    },
};

/// `LOGICALREP_PROTO_MIN_VERSION_NUM` .. `LOGICALREP_PROTO_MAX_VERSION_NUM`.
const PROTO_MIN: u32 = 1;
const PROTO_MAX: u32 = 4;
const PROTO_STREAM: u32 = 2;
const PROTO_TWOPHASE: u32 = 3;
const PROTO_STREAM_PARALLEL: u32 = 4;
/// `FirstGenbkiObjectId`: types below are built in.
const FIRST_GENBKI_OBJECT_ID: Oid = 10000;
const PG_CATALOG: &str = "pg_catalog";

struct PgOutput;

/// `PGOutputData` and the session's `RelationSyncCache`.
struct State {
    binary: bool,
    messages: bool,
    publish_no_origin: bool,
    publications: Vec<String>,
    /// The Relation (and Type) messages last sent per relation: sent
    /// again when the catalogs change it (`schema_sent`).
    schema_sent: HashMap<Oid, Vec<u8>>,
    /// `PGOutputTxnData.sent_begin_txn`.
    sent_begin: bool,
    /// `streaming = parallel` (stream aborts carry their LSN and time).
    parallel: bool,
    /// `in_streaming`: the open block's top-level xid, and the
    /// (sub)transaction of the change being sent.
    stream: Option<(u32, u32)>,
    /// Transactions with a block sent (`rbtxn_is_streamed`).
    streamed: HashSet<u32>,
    /// Relation messages sent in each streamed transaction
    /// (`streamed_txns`): they count once it commits.
    stream_schema: HashMap<u32, HashMap<Oid, Vec<u8>>>,
    /// Missing publications warned about (once until they appear).
    warned: HashSet<String>,
}

fn conflicting() -> ext::Error {
    error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options")
}

/// `defGetBoolean`.
fn bool_opt(name: &str, v: &Option<String>) -> Result<bool> {
    let Some(v) = v else { return Ok(true) };
    ext::util::parse_bool(v)
        .ok_or_else(|| error!(sqlstate::SYNTAX_ERROR, "%s requires a Boolean value", name))
}

/// `defGetString`.
fn str_opt<'a>(name: &str, v: &'a Option<String>) -> Result<&'a str> {
    v.as_deref()
        .ok_or_else(|| error!(sqlstate::SYNTAX_ERROR, "%s requires a parameter", name))
}

impl OutputPlugin for PgOutput {
    fn startup(
        &self,
        _cx: &dyn Cx,
        options: &[(String, Option<String>)],
        is_init: bool,
    ) -> Result<(Box<dyn Decoder>, Options)> {
        let mut s = State {
            binary: false,
            messages: false,
            publish_no_origin: false,
            publications: Vec::new(),
            schema_sent: HashMap::new(),
            sent_begin: false,
            parallel: false,
            stream: None,
            streamed: HashSet::new(),
            stream_schema: HashMap::new(),
            warned: HashSet::new(),
        };
        let mut opt = Options {
            binary: true,
            ..Default::default()
        };
        if is_init {
            return Ok((Box::new(s), opt));
        }
        // parse_output_parameters
        let mut given = [false; 7];
        let mut version = None;
        let mut streaming = "off".to_string();
        let mut two_phase = false;
        for (name, v) in options {
            let i = match name.as_str() {
                "proto_version" => 0,
                "publication_names" => 1,
                "binary" => 2,
                "messages" => 3,
                "streaming" => 4,
                "two_phase" => 5,
                "origin" => 6,
                _ => {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "unrecognized pgoutput option: %s",
                        name.as_str()
                    ));
                }
            };
            if given[i] {
                return Err(conflicting());
            }
            given[i] = true;
            match i {
                0 => {
                    let val = str_opt(name, v)?;
                    let parsed: u64 = (!val.is_empty() && val.bytes().all(|b| b.is_ascii_digit()))
                        .then(|| val.parse().ok())
                        .flatten()
                        .ok_or_else(|| {
                            error!(sqlstate::INVALID_PARAMETER_VALUE, "invalid proto_version")
                        })?;
                    if parsed > u32::MAX as u64 {
                        return Err(error!(
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "proto_version \"%s\" out of range", val
                        ));
                    }
                    version = Some(parsed as u32);
                }
                1 => {
                    s.publications =
                        ext::hooks::split_identifier_string(str_opt(name, v)?, b',', "UTF8")
                            .ok_or_else(|| {
                                error!(sqlstate::INVALID_NAME, "invalid publication_names syntax")
                            })?;
                }
                2 => s.binary = bool_opt(name, v)?,
                3 => s.messages = bool_opt(name, v)?,
                4 => {
                    // defGetStreamingMode
                    streaming = match v.as_deref() {
                        None => "on".into(),
                        Some(x) if x.eq_ignore_ascii_case("parallel") => "parallel".into(),
                        Some(x) => match ext::util::parse_bool(x) {
                            Some(true) => "on".into(),
                            Some(false) => "off".into(),
                            None => {
                                return Err(error!(
                                    sqlstate::SYNTAX_ERROR,
                                    "%s requires a Boolean value or \"parallel\"",
                                    name.as_str()
                                ));
                            }
                        },
                    };
                }
                5 => two_phase = bool_opt(name, v)?,
                _ => {
                    let o = str_opt(name, v)?;
                    s.publish_no_origin = if o.eq_ignore_ascii_case("none") {
                        true
                    } else if o.eq_ignore_ascii_case("any") {
                        false
                    } else {
                        return Err(error!(
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "unrecognized origin value: \"%s\"", o
                        ));
                    };
                }
            }
        }
        let Some(version) = version else {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "option \"%s\" missing", "proto_version"
            ));
        };
        if !given[1] {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "option \"%s\" missing", "publication_names"
            ));
        }
        if version > PROTO_MAX {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "client sent proto_version=%d but server only supports protocol %d or lower",
                version as i32,
                PROTO_MAX as i32
            ));
        }
        if version < PROTO_MIN {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "client sent proto_version=%d but server only supports protocol %d or higher",
                version as i32,
                PROTO_MIN as i32
            ));
        }
        if streaming == "on" && version < PROTO_STREAM {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "requested proto_version=%d does not support streaming, need %d or higher",
                version as i32,
                PROTO_STREAM as i32
            ));
        }
        if streaming == "parallel" && version < PROTO_STREAM_PARALLEL {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "requested proto_version=%d does not support parallel streaming, need %d or higher",
                version as i32,
                PROTO_STREAM_PARALLEL as i32
            ));
        }
        opt.streaming = streaming != "off";
        s.parallel = streaming == "parallel";
        if two_phase && version < PROTO_TWOPHASE {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "requested proto_version=%d does not support two-phase commit, need %d or higher",
                version as i32,
                PROTO_TWOPHASE as i32
            ));
        }
        // ctx->twophase (off while the slot is made: returned above)
        opt.twophase = true;
        opt.twophase_opt_given = two_phase;
        Ok((Box::new(s), opt))
    }
}

/// pqformat's `pq_send*` on a message under construction.
trait Put {
    fn byte(&mut self, b: u8) -> &mut Self;
    fn i16(&mut self, v: i16) -> &mut Self;
    fn i32(&mut self, v: i32) -> &mut Self;
    fn i64(&mut self, v: i64) -> &mut Self;
    fn string(&mut self, s: &str) -> &mut Self;
}

impl Put for Vec<u8> {
    fn byte(&mut self, b: u8) -> &mut Self {
        self.push(b);
        self
    }
    fn i16(&mut self, v: i16) -> &mut Self {
        self.extend_from_slice(&v.to_be_bytes());
        self
    }
    fn i32(&mut self, v: i32) -> &mut Self {
        self.extend_from_slice(&v.to_be_bytes());
        self
    }
    fn i64(&mut self, v: i64) -> &mut Self {
        self.extend_from_slice(&v.to_be_bytes());
        self
    }
    fn string(&mut self, s: &str) -> &mut Self {
        self.extend_from_slice(s.as_bytes());
        self.push(0);
        self
    }
}

/// `logicalrep_write_namespace`.
fn namespace(m: &mut Vec<u8>, nsp: &str) {
    m.string(if nsp == PG_CATALOG { "" } else { nsp });
}

/// `logicalrep_should_publish_column`.
fn publish_column(col: &ext::decoding::Column, p: &Published) -> bool {
    if col.dropped {
        return false;
    }
    if let Some(c) = &p.columns {
        return c.contains(&col.attnum);
    }
    match col.generated {
        0 => true,
        b's' => p.stored_gencols,
        _ => false,
    }
}

impl State {
    /// `pgoutput_send_begin` (+ `send_repl_origin`).
    /// `get_rel_sync_entry`'s publications: `LoadPublications` warns of
    /// the missing ones.
    fn published(&mut self, cx: &dyn Cx, relid: Oid) -> Result<Published> {
        let p = cx.published(&self.publications, relid)?;
        self.warned.retain(|n| p.missing.contains(n));
        for n in &p.missing {
            if self.warned.insert(n.clone()) {
                cx.notice(
                    ext::Error::new(
                        ext::Level::Warning,
                        sqlstate::UNDEFINED_OBJECT,
                        "skipped loading publication \"%s\"",
                        ext::args![n.as_str()],
                    )
                    .detail(
                        "The publication does not exist at this point in the WAL.",
                        vec![],
                    )
                    .hint("Create the publication if it does not exist.", vec![]),
                );
            }
        }
        Ok(p)
    }

    fn send_begin(&mut self, cx: &dyn Cx, out: &mut Writer, txn: &Txn) -> Result<()> {
        let mut m = Vec::new();
        m.byte(b'B')
            .i64(txn.commit_lsn as i64)
            .i64(txn.commit_time)
            .i32(txn.xid as i32);
        out.write(m);
        if txn.origin_id != 0
            && let Some(name) = cx.origin_name(txn.origin_id)?
        {
            let mut m = Vec::new();
            m.byte(b'O').i64(txn.origin_lsn as i64).string(&name);
            out.write(m);
        }
        self.sent_begin = true;
        Ok(())
    }

    /// `logicalrep_write_prepare_common` (`P` PREPARE, `p` STREAM PREPARE).
    fn send_prepare(&self, out: &mut Writer, kind: u8, txn: &Txn, prepare_lsn: u64) {
        let mut m = Vec::new();
        m.byte(kind)
            .byte(0)
            .i64(prepare_lsn as i64)
            .i64(txn.end_lsn as i64)
            .i64(txn.prepare_time)
            .i32(txn.xid as i32)
            .string(&txn.gid);
        out.write(m);
    }

    /// `maybe_send_schema`: the ancestor's schema first when changes go
    /// out as the ancestor's.
    fn maybe_send_schema(
        &mut self,
        cx: &dyn Cx,
        out: &mut Writer,
        rel: &Relation,
        p: &Published,
    ) -> Result<()> {
        if p.publish_as != rel.oid {
            let a = cx.decoding_relation(p.publish_as)?;
            self.send_relation(cx, out, &a, p)?;
        }
        self.send_relation(cx, out, rel, p)
    }

    /// `send_relation_and_attrs`, unless the same was sent before.
    fn send_relation(
        &mut self,
        cx: &dyn Cx,
        out: &mut Writer,
        rel: &Relation,
        p: &Published,
    ) -> Result<()> {
        let mut msgs = Vec::new();
        for c in rel.columns.iter().filter(|c| publish_column(c, p)) {
            if c.typ < FIRST_GENBKI_OBJECT_ID {
                continue;
            }
            // logicalrep_write_typ
            let t = cx.type_info(c.typ)?;
            let mut m = Vec::new();
            m.byte(b'Y').i32(c.typ as i32);
            namespace(&mut m, &t.namespace);
            m.string(&t.name);
            msgs.push(m);
        }
        // logicalrep_write_rel
        let mut m = Vec::new();
        m.byte(b'R').i32(rel.oid as i32);
        namespace(&mut m, &rel.namespace);
        m.string(&rel.name).byte(rel.replident);
        let cols: Vec<_> = rel
            .columns
            .iter()
            .filter(|c| publish_column(c, p))
            .collect();
        m.i16(cols.len() as i16);
        for c in cols {
            m.byte(c.key as u8)
                .string(&c.name)
                .i32(c.typ as i32)
                .i32(c.typmod);
        }
        msgs.push(m);
        let all: Vec<u8> = msgs.concat();
        let sent = match self.stream {
            Some((top, _)) => self.stream_schema.entry(top).or_default(),
            None => &mut self.schema_sent,
        };
        if sent.get(&rel.oid) == Some(&all) {
            return Ok(());
        }
        sent.insert(rel.oid, all);
        for m in msgs {
            self.emit(out, m);
        }
        Ok(())
    }

    /// `OutputPluginWrite` of message `m`, with the (sub)transaction's xid
    /// after its type byte in a streamed block.
    fn emit(&self, out: &mut Writer, mut m: Vec<u8>) {
        if let Some((_, xid)) = self.stream {
            m.splice(1..1, xid.to_be_bytes());
        }
        out.write(m);
    }

    /// `logicalrep_write_tuple`.
    fn tuple(
        &self,
        cx: &dyn Cx,
        m: &mut Vec<u8>,
        rel: &Relation,
        row: &[Value],
        p: &Published,
    ) -> Result<()> {
        let cols: Vec<_> = (rel.columns.iter().zip(row))
            .filter(|(c, _)| publish_column(c, p))
            .collect();
        m.i16(cols.len() as i16);
        for (c, v) in cols {
            match v {
                Value::Null => {
                    m.byte(b'n');
                }
                Value::UnchangedToast => {
                    m.byte(b'u');
                }
                Value::Datum(d) => {
                    let bin = if self.binary {
                        cx.type_send(c.typ, d)?
                    } else {
                        None
                    };
                    let (kind, data) = match bin {
                        Some(b) => (b'b', b),
                        None => (b't', cx.type_output(c.typ, d)?.into_bytes()),
                    };
                    m.byte(kind).i32(data.len() as i32);
                    m.extend_from_slice(&data);
                }
            }
        }
        Ok(())
    }
}

/// `execute_attr_map_slot`: a partition's row as its ancestor `to`'s
/// (columns matched by name).
fn map_row(from: &Relation, to: &Relation, row: &[Value]) -> Vec<Value> {
    (to.columns.iter())
        .map(|tc| {
            (!tc.dropped)
                .then(|| {
                    from.columns
                        .iter()
                        .position(|fc| !fc.dropped && fc.name == tc.name)
                })
                .flatten()
                .and_then(|i| row.get(i).cloned())
                .unwrap_or(Value::Null)
        })
        .collect()
}

/// The change kinds row filters are kept for (`PUBACTION_*`).
const INSERT: usize = 0;
const UPDATE: usize = 1;
const DELETE: usize = 2;

impl Decoder for State {
    /// `pgoutput_origin_filter`.
    fn filter_by_origin(&mut self, _origin: u16) -> bool {
        self.publish_no_origin
    }

    fn begin(&mut self, _cx: &dyn Cx, _out: &mut Writer, _txn: &Txn) -> Result<()> {
        // BEGIN waits for the first change (empty transactions aren't sent)
        self.sent_begin = false;
        Ok(())
    }

    fn commit(&mut self, cx: &dyn Cx, out: &mut Writer, txn: &Txn, commit_lsn: u64) -> Result<()> {
        if !self.sent_begin {
            cx.notice(ext::Error::new(
                ext::Level::Debug1,
                sqlstate::SUCCESSFUL_COMPLETION,
                "skipped replication of an empty transaction with XID: %u",
                ext::args![txn.xid],
            ));
            return Ok(());
        }
        let mut m = Vec::new();
        m.byte(b'C')
            .byte(0)
            .i64(commit_lsn as i64)
            .i64(txn.end_lsn as i64)
            .i64(txn.commit_time);
        out.write(m);
        self.sent_begin = false;
        Ok(())
    }

    fn change(
        &mut self,
        cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        rel: &Relation,
        change: &Change,
    ) -> Result<()> {
        let p = self.published(cx, rel.oid)?;
        let (mut action, old, new) = match change {
            Change::Insert { new } if p.insert => (INSERT, None, *new),
            Change::Update { old, new } if p.update => (UPDATE, *old, *new),
            Change::Delete { old: Some(old) } if p.delete => (DELETE, Some(*old), None),
            _ => return Ok(()),
        };
        let target = if p.publish_as != rel.oid {
            cx.decoding_relation(p.publish_as)?
        } else {
            rel.clone()
        };
        let map = |r: &[Value]| -> Vec<Value> {
            if p.publish_as != rel.oid {
                map_row(rel, &target, r)
            } else {
                r.to_vec()
            }
        };
        let old = old.map(map);
        let mut new = new.map(map);
        // pgoutput_row_filter
        let filters = &p.filters[action];
        if !filters.is_empty() {
            match (&old, &new) {
                (Some(o), Some(n)) => {
                    // an unchanged out-of-line value of the new row is the old one's
                    let n2: Vec<Value> = (n.iter().zip(o))
                        .map(|(nv, ov)| match nv {
                            Value::UnchangedToast if !matches!(ov, Value::UnchangedToast) => {
                                ov.clone()
                            }
                            _ => nv.clone(),
                        })
                        .collect();
                    let old_ok = cx.row_filter(target.oid, filters, o)?;
                    let new_ok = cx.row_filter(target.oid, filters, &n2)?;
                    match (old_ok, new_ok) {
                        (false, false) => return Ok(()),
                        (false, true) => {
                            action = INSERT;
                            new = Some(n2);
                        }
                        (true, false) => action = DELETE,
                        (true, true) => {}
                    }
                }
                (Some(r), None) | (None, Some(r)) => {
                    if !cx.row_filter(target.oid, filters, r)? {
                        return Ok(());
                    }
                }
                (None, None) => {}
            }
        }
        if !self.sent_begin && self.stream.is_none() {
            self.send_begin(cx, out, txn)?;
        }
        self.maybe_send_schema(cx, out, rel, &p)?;
        let mut m = Vec::new();
        match action {
            INSERT => {
                m.byte(b'I').i32(target.oid as i32).byte(b'N');
                self.tuple(cx, &mut m, &target, new.as_deref().unwrap_or(&[]), &p)?;
            }
            UPDATE => {
                m.byte(b'U').i32(target.oid as i32);
                if let Some(o) = &old {
                    m.byte(if target.replident == b'f' { b'O' } else { b'K' });
                    self.tuple(cx, &mut m, &target, o, &p)?;
                }
                m.byte(b'N');
                self.tuple(cx, &mut m, &target, new.as_deref().unwrap_or(&[]), &p)?;
            }
            _ => {
                // an UPDATE leaving the filter goes out as a DELETE of the old row
                m.byte(b'D').i32(target.oid as i32);
                m.byte(if target.replident == b'f' { b'O' } else { b'K' });
                self.tuple(cx, &mut m, &target, old.as_deref().unwrap_or(&[]), &p)?;
            }
        }
        self.emit(out, m);
        Ok(())
    }

    fn truncate(
        &mut self,
        cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        rels: &[Relation],
        cascade: bool,
        restart_seqs: bool,
    ) -> Result<()> {
        let mut relids = Vec::new();
        for rel in rels {
            let p = self.published(cx, rel.oid)?;
            if !p.truncate || (rel.is_partition && p.publish_as != rel.oid) {
                continue;
            }
            relids.push(rel.oid);
            if !self.sent_begin && self.stream.is_none() {
                self.send_begin(cx, out, txn)?;
            }
            self.maybe_send_schema(cx, out, rel, &p)?;
        }
        if relids.is_empty() {
            return Ok(());
        }
        let mut m = Vec::new();
        m.byte(b'T')
            .i32(relids.len() as i32)
            .byte(cascade as u8 | (restart_seqs as u8) << 1);
        for r in relids {
            m.i32(r as i32);
        }
        self.emit(out, m);
        Ok(())
    }

    fn message(
        &mut self,
        cx: &dyn Cx,
        out: &mut Writer,
        txn: Option<&Txn>,
        lsn: u64,
        transactional: bool,
        prefix: &str,
        content: &[u8],
    ) -> Result<()> {
        if !self.messages {
            return Ok(());
        }
        if transactional
            && let Some(t) = txn
            && !self.sent_begin
            && self.stream.is_none()
        {
            self.send_begin(cx, out, t)?;
        }
        let mut m = Vec::new();
        m.byte(b'M')
            .byte(transactional as u8)
            .i64(lsn as i64)
            .string(prefix)
            .i32(content.len() as i32);
        m.extend_from_slice(content);
        self.emit(out, m);
        Ok(())
    }

    /// `pgoutput_stream_start`.
    fn stream_start(&mut self, cx: &dyn Cx, out: &mut Writer, txn: &Txn) -> Result<()> {
        let first = self.streamed.insert(txn.xid);
        let mut m = Vec::new();
        m.byte(b'S').i32(txn.xid as i32).byte(first as u8);
        out.write(m);
        if first
            && txn.origin_id != 0
            && let Some(name) = cx.origin_name(txn.origin_id)?
        {
            let mut m = Vec::new();
            m.byte(b'O').i64(0).string(&name);
            out.write(m);
        }
        self.stream = Some((txn.xid, txn.xid));
        Ok(())
    }

    /// `pgoutput_stream_stop`.
    fn stream_stop(&mut self, _cx: &dyn Cx, out: &mut Writer, _txn: &Txn) -> Result<()> {
        out.write(vec![b'E']);
        self.stream = None;
        Ok(())
    }

    /// `pgoutput_stream_abort`.
    fn stream_abort(
        &mut self,
        _cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        xid: u32,
        abort_lsn: u64,
        abort_time: i64,
    ) -> Result<()> {
        let mut m = Vec::new();
        m.byte(b'A').i32(txn.xid as i32).i32(xid as i32);
        if self.parallel {
            m.i64(abort_lsn as i64).i64(abort_time);
        }
        out.write(m);
        // cleanup_rel_sync_cache
        self.stream_schema.remove(&txn.xid);
        if xid == txn.xid {
            self.streamed.remove(&xid);
        }
        Ok(())
    }

    /// `pgoutput_stream_commit`.
    fn stream_commit(
        &mut self,
        _cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        commit_lsn: u64,
    ) -> Result<()> {
        let mut m = Vec::new();
        m.byte(b'c')
            .i32(txn.xid as i32)
            .byte(0)
            .i64(commit_lsn as i64)
            .i64(txn.end_lsn as i64)
            .i64(txn.commit_time);
        out.write(m);
        // cleanup_rel_sync_cache
        if let Some(sent) = self.stream_schema.remove(&txn.xid) {
            self.schema_sent.extend(sent);
        }
        self.streamed.remove(&txn.xid);
        Ok(())
    }

    /// `pgoutput_begin_prepare_txn`: sent at once (no lazy BEGIN).
    fn begin_prepare(&mut self, cx: &dyn Cx, out: &mut Writer, txn: &Txn) -> Result<()> {
        let mut m = Vec::new();
        m.byte(b'b')
            .i64(txn.commit_lsn as i64)
            .i64(txn.end_lsn as i64)
            .i64(txn.prepare_time)
            .i32(txn.xid as i32)
            .string(&txn.gid);
        out.write(m);
        if txn.origin_id != 0
            && let Some(name) = cx.origin_name(txn.origin_id)?
        {
            let mut m = Vec::new();
            m.byte(b'O').i64(txn.origin_lsn as i64).string(&name);
            out.write(m);
        }
        self.sent_begin = true;
        Ok(())
    }

    /// `pgoutput_prepare_txn`.
    fn prepare(&mut self, _cx: &dyn Cx, out: &mut Writer, txn: &Txn, lsn: u64) -> Result<()> {
        self.send_prepare(out, b'P', txn, lsn);
        self.sent_begin = false;
        Ok(())
    }

    /// `pgoutput_commit_prepared_txn`.
    fn commit_prepared(
        &mut self,
        _cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        commit_lsn: u64,
    ) -> Result<()> {
        let mut m = Vec::new();
        m.byte(b'K')
            .byte(0)
            .i64(commit_lsn as i64)
            .i64(txn.end_lsn as i64)
            .i64(txn.commit_time)
            .i32(txn.xid as i32)
            .string(&txn.gid);
        out.write(m);
        Ok(())
    }

    /// `pgoutput_rollback_prepared_txn`.
    fn rollback_prepared(
        &mut self,
        _cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        prepare_end_lsn: u64,
        prepare_time: i64,
    ) -> Result<()> {
        let mut m = Vec::new();
        m.byte(b'r')
            .byte(0)
            .i64(prepare_end_lsn as i64)
            .i64(txn.end_lsn as i64)
            .i64(prepare_time)
            .i64(txn.commit_time)
            .i32(txn.xid as i32)
            .string(&txn.gid);
        out.write(m);
        Ok(())
    }

    /// `pgoutput_stream_prepare_txn`.
    fn stream_prepare(
        &mut self,
        _cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        prepare_lsn: u64,
    ) -> Result<()> {
        self.send_prepare(out, b'p', txn, prepare_lsn);
        // cleanup_rel_sync_cache: what PREPARE sent survives a rollback
        if let Some(sent) = self.stream_schema.remove(&txn.xid) {
            self.schema_sent.extend(sent);
        }
        self.streamed.remove(&txn.xid);
        Ok(())
    }

    fn stream_change(
        &mut self,
        cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        xid: u32,
        rel: &Relation,
        change: &Change,
    ) -> Result<()> {
        self.stream = Some((txn.xid, xid));
        let r = self.change(cx, out, txn, rel, change);
        self.stream = Some((txn.xid, txn.xid));
        r
    }

    fn stream_truncate(
        &mut self,
        cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        xid: u32,
        rels: &[Relation],
        cascade: bool,
        restart_seqs: bool,
    ) -> Result<()> {
        self.stream = Some((txn.xid, xid));
        let r = self.truncate(cx, out, txn, rels, cascade, restart_seqs);
        self.stream = Some((txn.xid, txn.xid));
        r
    }

    fn stream_message(
        &mut self,
        cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        lsn: u64,
        transactional: bool,
        prefix: &str,
        content: &[u8],
    ) -> Result<()> {
        self.message(cx, out, Some(txn), lsn, transactional, prefix, content)
    }
}
