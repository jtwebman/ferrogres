//! contrib/test_decoding/test_decoding.c: the example logical decoding
//! output plugin, a text line per transaction boundary, row change,
//! TRUNCATE and message.

use ext::decoding::{Change, Decoder, Options, OutputPlugin, Relation, Txn, Value, Writer};
use ext::hooks::quote_identifier;
use ext::{Cx, Datum, Function, Library, Registry, Result, error, sqlstate, typoid};

pub const LIBRARY: Library = Library {
    name: "test_decoding",
    register: |r: &mut Registry| {
        r.add(
            "_PG_output_plugin_init",
            Function::OutputPlugin(&TestDecoding),
        );
    },
};

struct TestDecoding;

struct State {
    include_xids: bool,
    include_timestamp: bool,
    skip_empty_xacts: bool,
    only_local: bool,
    /// `TestDecodingTxnData.xact_wrote_changes` of the open transaction.
    wrote: bool,
    /// Streamed transactions' `xact_wrote_changes`, and
    /// `stream_wrote_changes` of the open block.
    streams: std::collections::HashMap<u32, bool>,
    stream_wrote: bool,
}

fn bool_opt(name: &str, v: &Option<String>, default: bool) -> Result<bool> {
    let Some(v) = v else { return Ok(default) };
    ext::util::parse_bool(v).ok_or_else(|| {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "could not parse value \"%s\" for parameter \"%s\"",
            v.as_str(),
            name
        )
    })
}

impl OutputPlugin for TestDecoding {
    fn startup(
        &self,
        _cx: &dyn Cx,
        options: &[(String, Option<String>)],
        _is_init: bool,
    ) -> Result<(Box<dyn Decoder>, Options)> {
        let mut s = State {
            include_xids: true,
            include_timestamp: false,
            skip_empty_xacts: false,
            only_local: false,
            wrote: false,
            streams: Default::default(),
            stream_wrote: false,
        };
        let mut opt = Options {
            twophase: true,
            ..Options::default()
        };
        for (name, v) in options {
            match name.as_str() {
                "include-xids" => s.include_xids = bool_opt(name, v, true)?,
                "include-timestamp" => s.include_timestamp = bool_opt(name, v, true)?,
                "skip-empty-xacts" => s.skip_empty_xacts = bool_opt(name, v, true)?,
                "only-local" => s.only_local = bool_opt(name, v, true)?,
                "force-binary" if v.is_some() => opt.binary = bool_opt(name, v, false)?,
                "include-rewrites" if v.is_some() => {
                    opt.receive_rewrites = bool_opt(name, v, false)?;
                }
                "stream-changes" if v.is_some() => {
                    opt.streaming = bool_opt(name, v, false)?;
                }
                "force-binary" | "include-rewrites" | "stream-changes" => {}
                _ => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "option \"%s\" = \"%s\" is unknown",
                        name.as_str(),
                        v.as_deref().unwrap_or("(null)")
                    ));
                }
            }
        }
        Ok((Box::new(s), opt))
    }
}

impl State {
    fn output_begin(&self, out: &mut Writer, txn: &Txn) {
        out.write(if self.include_xids {
            format!("BEGIN {}", txn.xid)
        } else {
            "BEGIN".to_string()
        });
    }

    /// The BEGIN skip-empty-xacts held back, before the first change.
    fn first_change(&mut self, out: &mut Writer, txn: &Txn) {
        if self.skip_empty_xacts && !self.wrote {
            self.output_begin(out, txn);
        }
        self.wrote = true;
    }
}

impl State {
    /// `pg_output_stream_start`.
    fn output_stream_start(&self, out: &mut Writer, txn: &Txn) {
        out.write(if self.include_xids {
            format!("opening a streamed block for transaction TXN {}", txn.xid)
        } else {
            "opening a streamed block for transaction".to_string()
        });
    }

    /// The stream start skip-empty-xacts held back, before the block's
    /// first change.
    fn first_stream_change(&mut self, out: &mut Writer, txn: &Txn) {
        if self.skip_empty_xacts && !self.stream_wrote {
            self.output_stream_start(out, txn);
        }
        self.stream_wrote = true;
        self.streams.insert(txn.xid, true);
    }
}

/// `print_literal`.
fn print_literal(s: &mut String, typ: ext::Oid, v: &str) {
    const BIT: ext::Oid = 1560;
    const VARBIT: ext::Oid = 1562;
    match typ {
        typoid::INT2
        | typoid::INT4
        | typoid::INT8
        | typoid::OID
        | typoid::FLOAT4
        | typoid::FLOAT8
        | typoid::NUMERIC => s.push_str(v),
        BIT | VARBIT => {
            s.push_str("B'");
            s.push_str(v);
            s.push('\'');
        }
        typoid::BOOL => s.push_str(if v == "t" { "true" } else { "false" }),
        _ => {
            s.push('\'');
            for c in v.chars() {
                if c == '\'' {
                    s.push(c);
                }
                s.push(c);
            }
            s.push('\'');
        }
    }
}

/// `tuple_to_stringinfo`.
fn tuple(
    cx: &dyn Cx,
    s: &mut String,
    rel: &Relation,
    row: &[Value],
    skip_nulls: bool,
) -> Result<()> {
    for (col, v) in rel.columns.iter().zip(row) {
        if col.dropped || (skip_nulls && matches!(v, Value::Null)) {
            continue;
        }
        s.push(' ');
        s.push_str(&quote_identifier(&col.name));
        s.push('[');
        s.push_str(&cx.format_type_be(col.typ));
        s.push_str("]:");
        match v {
            Value::Null => s.push_str("null"),
            Value::UnchangedToast => s.push_str("unchanged-toast-datum"),
            Value::Datum(d) => print_literal(s, col.typ, &cx.type_output(col.typ, d)?),
        }
    }
    Ok(())
}

fn qualified(namespace: &str, name: &str) -> String {
    format!("{}.{}", quote_identifier(namespace), quote_identifier(name))
}

/// `quote_literal_cstr`.
fn quoted(s: &str) -> String {
    String::from_utf8_lossy(&ext::util::quote_literal(s.as_bytes())).into_owned()
}

impl State {
    /// A two-phase line: `what 'gid'`, the xid and the time if asked.
    fn twophase_line(&self, cx: &dyn Cx, what: &str, txn: &Txn, at: i64) -> Result<String> {
        let mut s = format!("{what} {}", quoted(&txn.gid));
        if self.include_xids {
            s.push_str(&format!(", txid {}", txn.xid));
        }
        if self.include_timestamp {
            let t = cx.type_output(typoid::TIMESTAMPTZ, &Datum::from_i64(at))?;
            s.push_str(&format!(" (at {t})"));
        }
        Ok(s)
    }
}

impl Decoder for State {
    fn filter_by_origin(&mut self, _origin: u16) -> bool {
        self.only_local
    }

    fn filter_prepare(&mut self, _xid: u32, gid: &str) -> bool {
        gid.contains("_nodecode")
    }

    fn begin_prepare(&mut self, cx: &dyn Cx, out: &mut Writer, txn: &Txn) -> Result<()> {
        self.begin(cx, out, txn)
    }

    fn prepare(&mut self, cx: &dyn Cx, out: &mut Writer, txn: &Txn, _lsn: u64) -> Result<()> {
        if self.skip_empty_xacts && !self.wrote {
            return Ok(());
        }
        out.write(self.twophase_line(cx, "PREPARE TRANSACTION", txn, txn.prepare_time)?);
        Ok(())
    }

    fn commit_prepared(
        &mut self,
        cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        _lsn: u64,
    ) -> Result<()> {
        out.write(self.twophase_line(cx, "COMMIT PREPARED", txn, txn.commit_time)?);
        Ok(())
    }

    fn rollback_prepared(
        &mut self,
        cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        _prepare_end_lsn: u64,
        _prepare_time: i64,
    ) -> Result<()> {
        out.write(self.twophase_line(cx, "ROLLBACK PREPARED", txn, txn.commit_time)?);
        Ok(())
    }

    fn stream_prepare(
        &mut self,
        cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        _lsn: u64,
    ) -> Result<()> {
        let wrote = self.streams.remove(&txn.xid).unwrap_or(false);
        if self.skip_empty_xacts && !wrote {
            return Ok(());
        }
        let mut s = match self.include_xids {
            true => format!(
                "preparing streamed transaction TXN {}, txid {}",
                quoted(&txn.gid),
                txn.xid
            ),
            false => format!("preparing streamed transaction {}", quoted(&txn.gid)),
        };
        if self.include_timestamp {
            let t = cx.type_output(typoid::TIMESTAMPTZ, &Datum::from_i64(txn.prepare_time))?;
            s.push_str(&format!(" (at {t})"));
        }
        out.write(s);
        Ok(())
    }

    fn begin(&mut self, _cx: &dyn Cx, out: &mut Writer, txn: &Txn) -> Result<()> {
        self.wrote = false;
        if !self.skip_empty_xacts {
            self.output_begin(out, txn);
        }
        Ok(())
    }

    fn commit(&mut self, cx: &dyn Cx, out: &mut Writer, txn: &Txn, _lsn: u64) -> Result<()> {
        if self.skip_empty_xacts && !self.wrote {
            return Ok(());
        }
        let mut s = if self.include_xids {
            format!("COMMIT {}", txn.xid)
        } else {
            "COMMIT".to_string()
        };
        if self.include_timestamp {
            let t = cx.type_output(typoid::TIMESTAMPTZ, &Datum::from_i64(txn.commit_time))?;
            s.push_str(&format!(" (at {t})"));
        }
        out.write(s);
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
        self.first_change(out, txn);
        let name = rel.rewrite_of.as_deref().unwrap_or(&rel.name);
        let mut s = format!("table {}:", qualified(&rel.namespace, name));
        match change {
            Change::Insert { new } => {
                s.push_str(" INSERT:");
                match new {
                    None => s.push_str(" (no-tuple-data)"),
                    Some(n) => tuple(cx, &mut s, rel, n, false)?,
                }
            }
            Change::Update { old, new } => {
                s.push_str(" UPDATE:");
                if let Some(o) = old {
                    s.push_str(" old-key:");
                    tuple(cx, &mut s, rel, o, true)?;
                    s.push_str(" new-tuple:");
                }
                match new {
                    None => s.push_str(" (no-tuple-data)"),
                    Some(n) => tuple(cx, &mut s, rel, n, false)?,
                }
            }
            Change::Delete { old } => {
                s.push_str(" DELETE:");
                match old {
                    None => s.push_str(" (no-tuple-data)"),
                    Some(o) => tuple(cx, &mut s, rel, o, true)?,
                }
            }
        }
        out.write(s);
        Ok(())
    }

    fn truncate(
        &mut self,
        _cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        rels: &[Relation],
        cascade: bool,
        restart_seqs: bool,
    ) -> Result<()> {
        self.first_change(out, txn);
        let names: Vec<String> = (rels.iter())
            .map(|r| qualified(&r.namespace, &r.name))
            .collect();
        let mut s = format!("table {}: TRUNCATE:", names.join(", "));
        if restart_seqs || cascade {
            if restart_seqs {
                s.push_str(" restart_seqs");
            }
            if cascade {
                s.push_str(" cascade");
            }
        } else {
            s.push_str(" (no-flags)");
        }
        out.write(s);
        Ok(())
    }

    fn stream_start(&mut self, _cx: &dyn Cx, out: &mut Writer, txn: &Txn) -> Result<()> {
        self.streams.entry(txn.xid).or_insert(false);
        self.stream_wrote = false;
        if !self.skip_empty_xacts {
            self.output_stream_start(out, txn);
        }
        Ok(())
    }

    fn stream_stop(&mut self, _cx: &dyn Cx, out: &mut Writer, txn: &Txn) -> Result<()> {
        if self.skip_empty_xacts && !self.stream_wrote {
            return Ok(());
        }
        out.write(if self.include_xids {
            format!("closing a streamed block for transaction TXN {}", txn.xid)
        } else {
            "closing a streamed block for transaction".to_string()
        });
        Ok(())
    }

    fn stream_abort(
        &mut self,
        _cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        xid: u32,
        _abort_lsn: u64,
        _abort_time: i64,
    ) -> Result<()> {
        let wrote = self.streams.get(&txn.xid).copied().unwrap_or(false);
        if xid == txn.xid {
            self.streams.remove(&xid);
        }
        if self.skip_empty_xacts && !wrote {
            return Ok(());
        }
        out.write(if self.include_xids {
            format!("aborting streamed (sub)transaction TXN {xid}")
        } else {
            "aborting streamed (sub)transaction".to_string()
        });
        Ok(())
    }

    fn stream_commit(&mut self, cx: &dyn Cx, out: &mut Writer, txn: &Txn, _lsn: u64) -> Result<()> {
        let wrote = self.streams.remove(&txn.xid).unwrap_or(false);
        if self.skip_empty_xacts && !wrote {
            return Ok(());
        }
        let mut s = match self.include_xids {
            true => format!("committing streamed transaction TXN {}", txn.xid),
            false => "committing streamed transaction".to_string(),
        };
        if self.include_timestamp {
            let t = cx.type_output(typoid::TIMESTAMPTZ, &Datum::from_i64(txn.commit_time))?;
            s.push_str(&format!(" (at {t})"));
        }
        out.write(s);
        Ok(())
    }

    fn stream_change(
        &mut self,
        _cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        _xid: u32,
        _rel: &Relation,
        _change: &Change,
    ) -> Result<()> {
        self.first_stream_change(out, txn);
        let s = match self.include_xids {
            true => format!("streaming change for TXN {}", txn.xid),
            false => "streaming change for transaction".to_string(),
        };
        out.write(s);
        Ok(())
    }

    fn stream_truncate(
        &mut self,
        _cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        _xid: u32,
        _rels: &[Relation],
        _cascade: bool,
        _restart_seqs: bool,
    ) -> Result<()> {
        self.first_stream_change(out, txn);
        let s = match self.include_xids {
            true => format!("streaming truncate for TXN {}", txn.xid),
            false => "streaming truncate for transaction".to_string(),
        };
        out.write(s);
        Ok(())
    }

    fn stream_message(
        &mut self,
        _cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        _lsn: u64,
        transactional: bool,
        prefix: &str,
        content: &[u8],
    ) -> Result<()> {
        if transactional {
            self.first_stream_change(out, txn);
            out.write(format!(
                "streaming message: transactional: 1 prefix: {}, sz: {}",
                prefix,
                content.len()
            ));
        } else {
            let mut b = format!(
                "streaming message: transactional: 0 prefix: {}, sz: {} content:",
                prefix,
                content.len()
            )
            .into_bytes();
            b.extend_from_slice(content);
            out.write(b);
        }
        Ok(())
    }

    fn message(
        &mut self,
        _cx: &dyn Cx,
        out: &mut Writer,
        txn: Option<&Txn>,
        _lsn: u64,
        transactional: bool,
        prefix: &str,
        content: &[u8],
    ) -> Result<()> {
        if transactional && let Some(t) = txn {
            self.first_change(out, t);
        }
        let mut b = format!(
            "message: transactional: {} prefix: {}, sz: {} content:",
            transactional as i32,
            prefix,
            content.len()
        )
        .into_bytes();
        b.extend_from_slice(content);
        out.write(b);
        Ok(())
    }
}
