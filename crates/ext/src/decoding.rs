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
}

/// A column of a [`Relation`] (`pg_attribute`).
#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub typ: Oid,
    pub typmod: i32,
    pub dropped: bool,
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
#[derive(Clone, Copy, Debug)]
pub struct Txn {
    pub xid: u32,
    /// `commit_time` (a timestamptz).
    pub commit_time: i64,
    pub first_lsn: u64,
    pub end_lsn: u64,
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
    /// `shutdown_cb`.
    fn shutdown(&mut self, _cx: &dyn Cx) {}
}
