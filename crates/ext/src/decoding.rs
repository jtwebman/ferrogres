//! Logical decoding output plugins (replication/output_plugin.h).
//!
//! A library registers its plugin as [`crate::Function::OutputPlugin`]
//! under the symbol `_PG_output_plugin_init`; a logical slot's plugin name
//! is the library's name. Decoding a slot calls [`OutputPlugin::startup`]
//! with the options of `pg_logical_slot_get_changes(..., VARIADIC options)`
//! or `START_REPLICATION ... LOGICAL (options)`, then the
//! [`Decoder`]'s callbacks for each committed transaction in commit order:
//! `begin`, a `change` / `truncate` / transactional `message` per change,
//! `commit`. Non-transactional messages come outside transactions.
//!
//! The plugin's output goes through the [`Writer`]
//! (`OutputPluginPrepareWrite` + `OutputPluginWrite`): each
//! [`Writer::write`] is one row of `pg_logical_slot_get_changes` (or one
//! `XLogData` message of the walsender), at the position of the callback
//! (the transaction's first change for `begin`, the change's LSN, the end
//! of the commit record for `commit`).
//!
//! A plugin that sets [`Options::streaming`] may get a big transaction
//! before it ends (`logical_decoding_work_mem`): blocks of its changes
//! between `stream_start` and `stream_stop` (`stream_change`,
//! `stream_truncate`, `stream_message`), then `stream_commit` (after a
//! last block) or `stream_abort`, also for each of its subtransactions
//! that rolled back after being streamed.
//!
//! With [`Options::twophase`] on a `two_phase` slot, a prepared
//! transaction comes at its PREPARE (`begin_prepare`, its changes,
//! `prepare`; or `stream_prepare` after its last streamed block), then
//! `commit_prepared` or `rollback_prepared` when it is finished, unless
//! `filter_prepare` says to decode it at COMMIT PREPARED as usual.
//!
//! Values come as the catalogs were when the change was made (dropped
//! columns included, flagged); type output and names go through the
//! [`crate::Cx`] as usual.

use crate::{Cx, Datum, Oid, Result};

/// `OutputPluginOptions`, set by [`OutputPlugin::startup`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// `OUTPUT_PLUGIN_BINARY_OUTPUT`: the textual SQL functions refuse it.
    pub binary: bool,
    /// `receive_rewrites`: changes to a table rewrite's transient heap too.
    pub receive_rewrites: bool,
    /// `ctx->streaming`: in-progress transactions are streamed (the
    /// `stream_*` callbacks).
    pub streaming: bool,
    /// `ctx->twophase`: the plugin has the two-phase callbacks. Prepared
    /// transactions are decoded at PREPARE when the slot has `two_phase`
    /// (or `twophase_opt_given`, which then turns it on).
    pub twophase: bool,
    /// `ctx->twophase_opt_given`: the client asked for two-phase decoding.
    pub twophase_opt_given: bool,
}

/// A column of a [`Relation`] (`pg_attribute`).
#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub typ: Oid,
    pub typmod: i32,
    pub dropped: bool,
    /// Part of the replica identity (every column with `REPLICA IDENTITY
    /// FULL`; `RelationGetIdentityKeyBitmap`).
    pub key: bool,
    /// `attgenerated`: 0, `s` stored or `v` virtual.
    pub generated: u8,
    pub attnum: i16,
}

/// The relation a change is for, as the catalogs were then.
#[derive(Clone, Debug)]
pub struct Relation {
    pub oid: Oid,
    pub namespace: String,
    pub name: String,
    /// `relrewrite`'s name, for the transient heap of a table rewrite.
    pub rewrite_of: Option<String>,
    pub columns: Vec<Column>,
    /// `relkind` (`r`, or `p` for a partitioned table in a TRUNCATE).
    pub kind: u8,
    pub is_partition: bool,
    /// `relreplident`: `d`, `n`, `f` or `i`.
    pub replident: u8,
}

/// What a client's publications publish of a relation (pgoutput.c
/// `get_rel_sync_entry`: `pg_publication`, `pg_publication_rel`,
/// `pg_publication_namespace`, partition ancestors).
#[derive(Clone, Debug, Default)]
pub struct Published {
    pub insert: bool,
    pub update: bool,
    pub delete: bool,
    pub truncate: bool,
    /// The relation changes go out as: the topmost published ancestor of a
    /// partition with `publish_via_partition_root`, else the relation.
    pub publish_as: Oid,
    /// Row filters (`prqual`s, OR-ed) for INSERT, UPDATE and DELETE:
    /// empty for no filter.
    pub filters: [Vec<String>; 3],
    /// The column list (attnums of `publish_as`), if any.
    pub columns: Option<Vec<i16>>,
    /// `publish_generated_columns = stored`.
    pub stored_gencols: bool,
    /// Publications asked for that don't exist (at this point in the WAL).
    pub missing: Vec<String>,
}

/// One column's value in a decoded row.
#[derive(Clone, Debug)]
pub enum Value {
    Null,
    /// An out-of-line value the change didn't log (an UPDATE that kept it).
    UnchangedToast,
    Datum(Datum),
}

/// `ReorderBufferChange` of a row (`REORDER_BUFFER_CHANGE_INSERT` & co).
/// `None`: no row data was logged (`(no-tuple-data)`); an old row is the
/// replica identity's columns (the others NULL), or the whole row with
/// `REPLICA IDENTITY FULL`.
#[derive(Clone, Debug)]
pub enum Change<'a> {
    Insert {
        new: Option<&'a [Value]>,
    },
    Update {
        old: Option<&'a [Value]>,
        new: Option<&'a [Value]>,
    },
    Delete {
        old: Option<&'a [Value]>,
    },
}

/// `ReorderBufferTXN`, as the callbacks see it.
#[derive(Clone, Debug, Default)]
pub struct Txn {
    pub xid: u32,
    /// `final_lsn`: the commit record's start.
    pub commit_lsn: u64,
    /// `origin_id` (0: local) and `origin_lsn` of the commit.
    pub origin_id: u16,
    pub origin_lsn: u64,
    /// `commit_time` (a timestamptz).
    pub commit_time: i64,
    pub first_lsn: u64,
    pub end_lsn: u64,
    /// A prepared transaction's GID and `prepare_time`.
    pub gid: String,
    pub prepare_time: i64,
}

/// Where a plugin writes its output. Rows carry the position and xid the
/// server set for the callback.
#[derive(Debug, Default)]
pub struct Writer {
    lsn: u64,
    xid: u32,
    rows: Vec<(u64, u32, Vec<u8>)>,
}

impl Writer {
    /// `OutputPluginWrite`: one row of output.
    pub fn write(&mut self, data: impl Into<Vec<u8>>) {
        self.rows.push((self.lsn, self.xid, data.into()));
    }

    /// The server's: the position and xid of the rows written next.
    pub fn set_position(&mut self, lsn: u64, xid: u32) {
        (self.lsn, self.xid) = (lsn, xid);
    }

    /// The server's: how many rows were written since the last `take`.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The server's: the rows written so far.
    pub fn take(&mut self) -> Vec<(u64, u32, Vec<u8>)> {
        std::mem::take(&mut self.rows)
    }
}

/// An output plugin (`_PG_output_plugin_init`'s callbacks).
pub trait OutputPlugin: Send + Sync {
    /// `startup_cb`: the session's decoder for these options (name, value;
    /// a value-less option is `None`). `is_init`: the slot is being
    /// created (no changes follow).
    fn startup(
        &self,
        cx: &dyn Cx,
        options: &[(String, Option<String>)],
        is_init: bool,
    ) -> Result<(Box<dyn Decoder>, Options)>;
}

/// A decoding session's plugin state and callbacks.
pub trait Decoder {
    /// `filter_by_origin_cb`: `true` skips what came from replication
    /// origin `origin` (non-zero): its transactions entirely, and its
    /// non-transactional messages.
    fn filter_by_origin(&mut self, _origin: u16) -> bool {
        false
    }
    /// `begin_cb`.
    fn begin(&mut self, cx: &dyn Cx, out: &mut Writer, txn: &Txn) -> Result<()>;
    /// `change_cb`.
    fn change(
        &mut self,
        cx: &dyn Cx,
        out: &mut Writer,
        txn: &Txn,
        rel: &Relation,
        change: &Change,
    ) -> Result<()>;
    /// `truncate_cb`: one TRUNCATE's logged tables.
    fn truncate(
        &mut self,
        _cx: &dyn Cx,
        _out: &mut Writer,
        _txn: &Txn,
        _rels: &[Relation],
        _cascade: bool,
        _restart_seqs: bool,
    ) -> Result<()> {
        Ok(())
    }
    /// `message_cb` (`txn` only for a transactional message).
    #[allow(clippy::too_many_arguments)]
    fn message(
        &mut self,
        _cx: &dyn Cx,
        _out: &mut Writer,
        _txn: Option<&Txn>,
        _lsn: u64,
        _transactional: bool,
        _prefix: &str,
        _content: &[u8],
    ) -> Result<()> {
        Ok(())
    }
    /// `commit_cb`.
    fn commit(&mut self, cx: &dyn Cx, out: &mut Writer, txn: &Txn, commit_lsn: u64) -> Result<()>;
    /// `stream_start_cb`: a block of the in-progress `txn` follows.
    fn stream_start(&mut self, _cx: &dyn Cx, _out: &mut Writer, _txn: &Txn) -> Result<()> {
        Ok(())
    }
    /// `stream_stop_cb`: the block ends.
    fn stream_stop(&mut self, _cx: &dyn Cx, _out: &mut Writer, _txn: &Txn) -> Result<()> {
        Ok(())
    }
    /// `stream_abort_cb`: streamed (sub)transaction `xid` of `txn`
    /// (`txn.xid` itself: the whole transaction) rolled back at
    /// `abort_lsn`, at `abort_time`.
    fn stream_abort(
        &mut self,
        _cx: &dyn Cx,
        _out: &mut Writer,
        _txn: &Txn,
        _xid: u32,
        _abort_lsn: u64,
        _abort_time: i64,
    ) -> Result<()> {
        Ok(())
    }
    /// `stream_commit_cb`: the streamed `txn` committed.
    fn stream_commit(
        &mut self,
        _cx: &dyn Cx,
        _out: &mut Writer,
        _txn: &Txn,
        _commit_lsn: u64,
    ) -> Result<()> {
        Ok(())
    }
    /// `stream_change_cb`: a change of (sub)transaction `xid` of `txn`.
    #[allow(clippy::too_many_arguments)]
    fn stream_change(
        &mut self,
        _cx: &dyn Cx,
        _out: &mut Writer,
        _txn: &Txn,
        _xid: u32,
        _rel: &Relation,
        _change: &Change,
    ) -> Result<()> {
        Ok(())
    }
    /// `stream_truncate_cb`: a TRUNCATE of (sub)transaction `xid`.
    #[allow(clippy::too_many_arguments)]
    fn stream_truncate(
        &mut self,
        _cx: &dyn Cx,
        _out: &mut Writer,
        _txn: &Txn,
        _xid: u32,
        _rels: &[Relation],
        _cascade: bool,
        _restart_seqs: bool,
    ) -> Result<()> {
        Ok(())
    }
    /// `stream_message_cb`: a transactional message in a streamed block.
    #[allow(clippy::too_many_arguments)]
    fn stream_message(
        &mut self,
        _cx: &dyn Cx,
        _out: &mut Writer,
        _txn: &Txn,
        _lsn: u64,
        _transactional: bool,
        _prefix: &str,
        _content: &[u8],
    ) -> Result<()> {
        Ok(())
    }
    /// `filter_prepare_cb`: `true` decodes prepared transaction `gid` at
    /// COMMIT PREPARED as an ordinary transaction instead.
    fn filter_prepare(&mut self, _xid: u32, _gid: &str) -> bool {
        false
    }
    /// `begin_prepare_cb`: the changes of prepared `txn` follow.
    fn begin_prepare(&mut self, _cx: &dyn Cx, _out: &mut Writer, _txn: &Txn) -> Result<()> {
        Ok(())
    }
    /// `prepare_cb`: `txn` was prepared (`txn.commit_lsn`: the PREPARE
    /// record's start, `end_lsn` its end).
    fn prepare(
        &mut self,
        _cx: &dyn Cx,
        _out: &mut Writer,
        _txn: &Txn,
        _prepare_lsn: u64,
    ) -> Result<()> {
        Ok(())
    }
    /// `commit_prepared_cb`: COMMIT PREPARED of `txn` (its `commit_*`
    /// fields are the commit's).
    fn commit_prepared(
        &mut self,
        _cx: &dyn Cx,
        _out: &mut Writer,
        _txn: &Txn,
        _commit_lsn: u64,
    ) -> Result<()> {
        Ok(())
    }
    /// `rollback_prepared_cb`: ROLLBACK PREPARED of `txn`, whose PREPARE
    /// ended at `prepare_end_lsn`.
    fn rollback_prepared(
        &mut self,
        _cx: &dyn Cx,
        _out: &mut Writer,
        _txn: &Txn,
        _prepare_end_lsn: u64,
        _prepare_time: i64,
    ) -> Result<()> {
        Ok(())
    }
    /// `stream_prepare_cb`: the streamed `txn` was prepared (after its
    /// last block).
    fn stream_prepare(
        &mut self,
        _cx: &dyn Cx,
        _out: &mut Writer,
        _txn: &Txn,
        _prepare_lsn: u64,
    ) -> Result<()> {
        Ok(())
    }
    /// `shutdown_cb`.
    fn shutdown(&mut self, _cx: &dyn Cx) {}
}
