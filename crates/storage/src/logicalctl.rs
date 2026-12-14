//! Logical decoding turned on and off while running
//! (replication/logical/logicalctl.c): at `wal_level` replica it is on
//! while a valid logical slot exists (`effective_wal_level` logical). The
//! state lives in [`crate::slot::Slots`]; this is what changes it and
//! WAL-logs the change (`XLOG_LOGICAL_DECODING_STATUS_CHANGE`), which
//! standbys follow on replay.
//!
//! Turning on is synchronous (the first logical slot's creation), turning
//! off is the checkpointer's ([`Cluster::disable_logical_decoding_if_necessary`])
//! after [`crate::slot::Slots::request_disable`].
// ponytail: no per-process XLogLogicalInfo cache and no procsignal
// barrier: every backend reads the shared flag, so a transaction can see it
// change midway (harmless, as upstream notes for transactions without xid).

use crate::xlog::{self, Lsn};
use crate::{Cluster, Transaction};
use errors::{Result, error, report, sqlstate};

fn lk<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The status change record (`xl_logical_decoding_status`: one bool).
pub(crate) fn status_record(on: bool) -> xlog::Record {
    let mut r = xlog::Record::new(
        xlog::RM_XLOG_ID,
        xlog::XLOG_LOGICAL_DECODING_STATUS_CHANGE,
        0,
    );
    r.main.push(on as u8);
    r
}

impl Cluster {
    fn write_status_record(&self, on: bool) -> Result<()> {
        self.buffers.with_wal(true, |w, smgr| {
            let end = w.insert_simple(smgr, &status_record(on))?;
            w.flush_to(smgr, end)
        })
    }

    // matches src/backend/replication/logical/logicalctl.c EnsureLogicalDecodingEnabled
    /// After creating a logical slot (held by `x`'s backend): turn logical
    /// decoding on if it is off. On a standby it can't be: it must still
    /// be on.
    pub fn ensure_logical_decoding_enabled(&self, x: &Transaction) -> Result<()> {
        if self.slots.wal_level_logical() {
            return Ok(());
        }
        if self.in_recovery() {
            if !self.slots.decoding_enabled() {
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "logical decoding on standby requires \"effective_wal_level\" >= \"logical\" on the primary"
                )
                .detail(
                    "Logical decoding was concurrently disabled during the logical replication slot creation.",
                    vec![],
                ));
            }
            return Ok(());
        }
        // PG_ENSURE_ERROR_CLEANUP(abort_logical_decoding_activation)
        self.enable_logical_decoding(0, Some(x)).inspect_err(|_| {
            self.slots.log(report!(
                Debug1,
                sqlstate::SUCCESSFUL_COMPLETION,
                "aborting logical decoding activation process"
            ));
            self.slots.request_disable();
        })
    }

    // matches src/backend/replication/logical/logicalctl.c EnableLogicalDecoding
    /// `lsn`: the end of the status change record replay is at (0: not
    /// replay).
    pub(crate) fn enable_logical_decoding(&self, lsn: Lsn, x: Option<&Transaction>) -> Result<()> {
        let s = &self.slots;
        {
            let mut ctl = lk(&s.ctl);
            if lsn != 0 {
                ctl.last_replayed_enable_lsn = lsn;
            }
            if ctl.enabled {
                ctl.pending_disable = false;
                return Ok(());
            }
            // from here on WAL carries what logical decoding needs
            ctl.xlog_logical_info = true;
            s.set_xlog_info(&ctl);
        }
        if let Some(x) = x {
            crate::injection_point!(x, "logical-decoding-activation")?;
        }
        let in_recovery = self.in_recovery();
        let mut ctl = lk(&s.ctl);
        if ctl.enabled {
            ctl.pending_disable = false;
            return Ok(());
        }
        ctl.enabled = true;
        if !in_recovery {
            self.write_status_record(true)?;
        }
        ctl.pending_disable = false;
        drop(ctl);
        if !in_recovery {
            s.log(report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "logical decoding is enabled upon creating a new logical replication slot"
            ));
        }
        Ok(())
    }

    // matches src/backend/replication/logical/logicalctl.c DisableLogicalDecodingIfNecessary
    /// The checkpointer's part: act on a pending request.
    pub fn disable_logical_decoding_if_necessary(&self) -> Result<()> {
        if !self.slots.wal_level_replica() || self.in_recovery() {
            return Ok(());
        }
        if !lk(&self.slots.ctl).pending_disable {
            return Ok(());
        }
        self.disable_logical_decoding()
    }

    // matches src/backend/replication/logical/logicalctl.c DisableLogicalDecoding
    pub(crate) fn disable_logical_decoding(&self) -> Result<()> {
        let s = &self.slots;
        let in_recovery = self.in_recovery();
        let mut ctl = lk(&s.ctl);
        if (!ctl.enabled && !ctl.xlog_logical_info) || (!in_recovery && s.logical_slot_exists()) {
            ctl.pending_disable = false;
            return Ok(());
        }
        // an interrupted activation leaves xlog_logical_info alone on
        let was_enabled = ctl.enabled;
        ctl.enabled = false;
        if !in_recovery && was_enabled {
            self.write_status_record(false)?;
        }
        ctl.xlog_logical_info = false;
        ctl.pending_disable = false;
        s.set_xlog_info(&ctl);
        if !in_recovery && was_enabled {
            s.log(report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "logical decoding is disabled because there are no valid logical replication slots"
            ));
        }
        Ok(())
    }

    // matches src/backend/replication/logical/logicalctl.c UpdateLogicalDecodingStatusEndOfRecovery
    /// At the end of recovery (and every startup): logical decoding is on
    /// with `wal_level` logical or a valid logical slot. A change is
    /// WAL-logged into `w` (the WAL about to open for writing); returns
    /// the status, which the next checkpoint records.
    pub(crate) fn end_of_recovery_logical_status(
        &self,
        w: &mut xlog::Wal,
        log: &mut dyn FnMut(errors::PgError),
    ) -> Result<bool> {
        let s = &self.slots;
        let new = s.wal_level_logical() || s.logical_slot_exists();
        let mut ctl = lk(&s.ctl);
        if new != ctl.enabled {
            ctl.xlog_logical_info = new;
            ctl.enabled = new;
            ctl.pending_disable = false;
            s.set_xlog_info(&ctl);
            drop(ctl);
            log(report!(
                Debug1,
                sqlstate::SUCCESSFUL_COMPLETION,
                "update logical decoding status to %d at the end of recovery",
                new as i32
            ));
            w.insert_simple(&self.smgr, &status_record(new))?;
        }
        w.set_logical_decoding(new);
        Ok(new)
    }

    /// The server's `wal_level` (0 minimal, 1 replica, 2 logical), and
    /// the status its last checkpoint recorded (`StartupLogicalDecodingStatus`).
    pub fn startup_logical_decoding(&self, wal_level: u32) {
        self.slots.set_wal_level(wal_level);
        let at = xlog::CONTROL_CHECKPOINT_COPY + 24;
        (self.slots).startup_logical_status(self.control.raw.get(at).is_some_and(|&b| b != 0));
    }

    /// [`Cluster::end_of_recovery_logical_status`] for a server that
    /// started without archive recovery (its WAL is open).
    pub fn end_of_startup_logical_status(
        &self,
        log: &mut dyn FnMut(errors::PgError),
    ) -> Result<()> {
        self.buffers.with_wal(true, |w, _| {
            self.end_of_recovery_logical_status(w, log)?;
            Ok(())
        })
    }

    // matches src/backend/access/transam/xlog.c xlog_redo (XLOG_LOGICAL_DECODING_STATUS_CHANGE)
    /// Replay of a status change on a standby: the primary's status, and
    /// the logical slots go invalid when it went off.
    pub(crate) fn replay_logical_status(&self, on: bool, end: Lsn) -> Result<()> {
        if on {
            self.enable_logical_decoding(end, None)?;
        } else {
            self.disable_logical_decoding()?;
        }
        self.slots.log(report!(
            Debug1,
            sqlstate::SUCCESSFUL_COMPLETION,
            "update logical decoding status to %d during recovery",
            on as i32
        ));
        if !on {
            self.slots.invalidate_wal_level(&self.smgr);
        }
        Ok(())
    }

    /// `CheckPoint.logicalDecodingEnabled` for a checkpoint now.
    pub(crate) fn logical_decoding_for_checkpoint(&self) -> bool {
        self.slots.decoding_enabled()
    }
}
