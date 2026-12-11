//! pg_publication, pg_publication_rel, pg_publication_namespace,
//! pg_subscription and pg_subscription_rel rows with their dependencies
//! (src/backend/catalog/pg_publication.c `publication_add_relation`,
//! `publication_add_schema`; commands/publicationcmds.c `CreatePublication`,
//! `AlterPublicationOptions`, `AlterPublicationOwner_internal`,
//! `RemovePublicationById` and friends; commands/subscriptioncmds.c
//! `CreateSubscription`, `AlterSubscription`, `AlterSubscriptionOwner_internal`,
//! `DropSubscription`). Checks and name lookup are the query crate's.

use crate::ddl::*;
use crate::opcmds::owner_dep;
use crate::rows::make_array;
use crate::tablecmds::swap_in;
use crate::{
    CatalogSnapshot, DropPlan, PgPublication, PgPublicationNamespace, PgPublicationRel,
    PgSubscription, PgSubscriptionRel,
};
use errors::Result;
use storage::{Oid, Transaction};
use types::Datum;

pub const PG_PUBLICATION: Oid = 6104;
pub const PG_PUBLICATION_REL: Oid = 6106;
pub const PG_PUBLICATION_NAMESPACE: Oid = 6237;
pub const PG_SUBSCRIPTION: Oid = 6100;
pub const PG_SUBSCRIPTION_REL: Oid = 6102;

fn o(v: &[Option<Datum>], i: usize) -> Oid {
    v[i].as_ref().map_or(0, |d| d.as_oid())
}

/// A publication's flags (`PublicationActions`, `pubviaroot`, `pubgencols`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PubFlags {
    pub all_tables: bool,
    pub all_sequences: bool,
    pub insert: bool,
    pub update: bool,
    pub delete: bool,
    pub truncate: bool,
    pub via_root: bool,
    /// `n` or `s`.
    pub gencols: u8,
}

/// What CREATE SUBSCRIPTION stores.
#[derive(Clone, Debug, Default)]
pub struct NewSubscription {
    pub name: String,
    pub owner: Oid,
    pub enabled: bool,
    pub binary: bool,
    pub stream: u8,
    pub two_phase: u8,
    pub disable_on_err: bool,
    pub password_required: bool,
    pub run_as_owner: bool,
    pub failover: bool,
    pub retain_dead_tuples: bool,
    pub max_retention: i32,
    pub server: Oid,
    pub conninfo: Option<String>,
    pub slot_name: Option<String>,
    pub sync_commit: String,
    pub wal_rcv_timeout: String,
    pub publications: Vec<String>,
    pub origin: String,
}

/// `recordDependencyOnOwner` of a subscription (a shared object: dbid 0).
fn sub_owner_dep(w: &Writer, id: Oid, owner: Oid) -> Result<()> {
    if owner == BOOTSTRAP_SUPERUSERID {
        return Ok(());
    }
    w.insert(
        PG_SHDEPEND,
        vec![
            ("dbid", oid(0)),
            ("classid", oid(PG_SUBSCRIPTION)),
            ("objid", oid(id)),
            ("objsubid", int4(0)),
            ("refclassid", oid(PG_AUTHID)),
            ("refobjid", oid(owner)),
            ("deptype", ch(b'o')),
        ],
    )
    .map(drop)
}

fn int2vector(attrs: &[i16]) -> Option<Datum> {
    let e: Vec<Datum> = attrs.iter().map(|&a| Datum::from_i16(a)).collect();
    Some(make_array(21, 0, &e, 2, b's'))
}

impl CatalogSnapshot {
    /// PUBLICATIONNAME
    pub fn publication_by_name(&self, n: &str) -> Option<&PgPublication> {
        self.rows.publication.iter().find(|p| p.pubname == n)
    }
    /// PUBLICATIONOID
    pub fn publication_by_oid(&self, id: Oid) -> Option<&PgPublication> {
        self.rows.publication.iter().find(|p| p.oid == id)
    }
    /// PUBLICATIONRELMAP
    pub fn publication_rel(&self, relid: Oid, pubid: Oid) -> Option<&PgPublicationRel> {
        (self.rows.publication_rel.iter()).find(|p| p.prrelid == relid && p.prpubid == pubid)
    }
    /// PUBLICATIONREL
    pub fn publication_rel_by_oid(&self, id: Oid) -> Option<&PgPublicationRel> {
        self.rows.publication_rel.iter().find(|p| p.oid == id)
    }
    /// PUBLICATIONNAMESPACEMAP
    pub fn publication_namespace(&self, nsp: Oid, pubid: Oid) -> Option<&PgPublicationNamespace> {
        (self.rows.publication_namespace.iter()).find(|p| p.pnnspid == nsp && p.pnpubid == pubid)
    }
    /// PUBLICATIONNAMESPACE
    pub fn publication_namespace_by_oid(&self, id: Oid) -> Option<&PgPublicationNamespace> {
        self.rows.publication_namespace.iter().find(|p| p.oid == id)
    }
    /// SUBSCRIPTIONNAME (of this database)
    pub fn subscription_by_name(&self, n: &str) -> Option<&PgSubscription> {
        self.rows.subscription.iter().find(|s| s.subname == n)
    }
    /// SUBSCRIPTIONOID
    pub fn subscription_by_oid(&self, id: Oid) -> Option<&PgSubscription> {
        self.rows.subscription.iter().find(|s| s.oid == id)
    }

    /// `CreatePublication`'s row and owner dependency.
    pub fn pub_insert(
        &self,
        x: &Transaction,
        name_: &str,
        owner: Oid,
        f: PubFlags,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.publication_by_oid(i).is_some())?;
        let row: PgPublication = w.insert_row(vec![
            ("oid", oid(id)),
            ("pubname", name(name_)),
            ("pubowner", oid(owner)),
            ("puballtables", boolean(f.all_tables)),
            ("puballsequences", boolean(f.all_sequences)),
            ("pubinsert", boolean(f.insert)),
            ("pubupdate", boolean(f.update)),
            ("pubdelete", boolean(f.delete)),
            ("pubtruncate", boolean(f.truncate)),
            ("pubviaroot", boolean(f.via_root)),
            ("pubgencols", ch(f.gencols)),
        ])?;
        owner_dep(&w, PG_PUBLICATION, id, owner)?;
        let mut rows = self.rows.clone();
        rows.publication.push(row);
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `AlterPublicationOptions` / `AlterPublicationAllFlags`: replace the
    /// flags (`actions`: the four publish actions, `via_root`, `gencols`,
    /// the ALL flags; `None` leaves them).
    pub fn pub_update(
        &self,
        x: &Transaction,
        id: Oid,
        actions: Option<[bool; 4]>,
        via_root: Option<bool>,
        gencols: Option<u8>,
        all: Option<(bool, bool)>,
    ) -> Result<CatalogSnapshot> {
        let new = self.update::<PgPublication>(
            x,
            |r| r.oid == id,
            |_, e| {
                if let Some(a) = actions {
                    for (c, v) in ["pubinsert", "pubupdate", "pubdelete", "pubtruncate"]
                        .into_iter()
                        .zip(a)
                    {
                        e.set(c, boolean(v));
                    }
                }
                if let Some(v) = via_root {
                    e.set("pubviaroot", boolean(v));
                }
                if let Some(v) = gencols {
                    e.set("pubgencols", ch(v));
                }
                if let Some((t, s)) = all {
                    e.set("puballtables", boolean(t));
                    e.set("puballsequences", boolean(s));
                }
            },
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.publication, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// ALTER PUBLICATION ... RENAME TO.
    pub fn pub_rename(&self, x: &Transaction, id: Oid, n: &str) -> Result<CatalogSnapshot> {
        let new =
            self.update::<PgPublication>(x, |r| r.oid == id, |_, e| e.set("pubname", name(n)))?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.publication, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// The owner change of `AlterPublicationOwner_internal` and
    /// `AlterSubscriptionOwner_internal`: the row and the owner dependency.
    pub fn pubsub_set_owner(
        &self,
        x: &Transaction,
        class: Oid,
        id: Oid,
        owner: Oid,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        if class == PG_PUBLICATION {
            let new = self.update::<PgPublication>(
                x,
                |r| r.oid == id,
                |_, e| e.set("pubowner", oid(owner)),
            )?;
            swap_in(&mut rows.publication, new, |r| r.oid);
        } else {
            let new = self.update::<PgSubscription>(
                x,
                |r| r.oid == id,
                |_, e| e.set("subowner", oid(owner)),
            )?;
            swap_in(&mut rows.subscription, new, |r| r.oid);
        }
        // a subscription is a shared object: its dependencies have no database
        let dbid = if class == PG_SUBSCRIPTION {
            0
        } else {
            self.db.oid
        };
        self.delete_where(x, PG_SHDEPEND, 7, |v| {
            o(v, 0) == dbid
                && o(v, 1) == class
                && o(v, 2) == id
                && v[6].as_ref().map(|d| d.as_char()) == Some(b'o')
        })?;
        let w = Writer { snap: self, x };
        if class == PG_SUBSCRIPTION {
            sub_owner_dep(&w, id, owner)?;
        } else {
            owner_dep(&w, class, id, owner)?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `publication_add_relation`'s row and dependencies. `refs` is what
    /// the row filter uses (`recordDependencyOnSingleRelExpr`); `attrs`
    /// the column list (sorted attnums, empty: none).
    #[allow(clippy::too_many_arguments)]
    pub fn pubrel_insert(
        &self,
        x: &Transaction,
        pubid: Oid,
        relid: Oid,
        except: bool,
        qual: Option<&str>,
        attrs: &[i16],
        refs: &[(Oid, Oid, i32)],
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.publication_rel_by_oid(i).is_some())?;
        let row: PgPublicationRel = w.insert_row(vec![
            ("oid", oid(id)),
            ("prpubid", oid(pubid)),
            ("prrelid", oid(relid)),
            ("prexcept", boolean(except)),
            ("prqual", qual.and_then(text)),
            (
                "prattrs",
                if attrs.is_empty() {
                    None
                } else {
                    int2vector(attrs)
                },
            ),
        ])?;
        let me = (PG_PUBLICATION_REL, id, 0);
        w.depend(me, (PG_PUBLICATION, pubid, 0), b'a')?;
        w.depend(me, (PG_CLASS, relid, 0), b'a')?;
        for &r in refs {
            w.depend(me, r, b'n')?;
        }
        for &a in attrs {
            w.depend(me, (PG_CLASS, relid, a as i32), b'n')?;
        }
        let mut rows = self.rows.clone();
        rows.publication_rel.push(row);
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `publication_add_schema`'s row and dependencies.
    pub fn pubnsp_insert(
        &self,
        x: &Transaction,
        pubid: Oid,
        schemaid: Oid,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.publication_namespace_by_oid(i).is_some())?;
        let row: PgPublicationNamespace = w.insert_row(vec![
            ("oid", oid(id)),
            ("pnpubid", oid(pubid)),
            ("pnnspid", oid(schemaid)),
        ])?;
        let me = (PG_PUBLICATION_NAMESPACE, id, 0);
        w.depend(me, (PG_PUBLICATION, pubid, 0), b'a')?;
        w.depend(me, (PG_NAMESPACE, schemaid, 0), b'a')?;
        let mut rows = self.rows.clone();
        rows.publication_namespace.push(row);
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// The publication, publication member and subscription rows of the
    /// objects in `plan` (`RemovePublicationById`,
    /// `RemovePublicationRelById`, `RemovePublicationSchemaById`,
    /// `DropSubscription`'s catalog part); their dependency rows go with
    /// the other dropped objects.
    pub(crate) fn drop_publication_objects(
        &self,
        x: &Transaction,
        plan: &DropPlan,
    ) -> Result<CatalogSnapshot> {
        let ids = |class: Oid| -> Vec<Oid> {
            plan.objects
                .iter()
                .filter(|p| p.0.0 == class && p.0.2 == 0)
                .map(|p| p.0.1)
                .collect()
        };
        let (pubs, prels, pnsps, subs) = (
            ids(PG_PUBLICATION),
            ids(PG_PUBLICATION_REL),
            ids(PG_PUBLICATION_NAMESPACE),
            ids(PG_SUBSCRIPTION),
        );
        if pubs.is_empty() && prels.is_empty() && pnsps.is_empty() && subs.is_empty() {
            return Ok(CatalogSnapshot::new(self.db, self.rows.clone()));
        }
        // (a dropped column's dependents must be gone before the column is)
        self.delete_where(x, PG_DEPEND, 2, |v| {
            let (c, i) = (o(v, 0), o(v, 1));
            (c == PG_PUBLICATION_REL && prels.contains(&i))
                || (c == PG_PUBLICATION_NAMESPACE && pnsps.contains(&i))
                || (c == PG_PUBLICATION && pubs.contains(&i))
        })?;
        self.delete_where(x, PG_PUBLICATION_REL, 1, |v| prels.contains(&o(v, 0)))?;
        self.delete_where(x, PG_PUBLICATION_NAMESPACE, 1, |v| pnsps.contains(&o(v, 0)))?;
        self.delete_where(x, PG_PUBLICATION, 1, |v| pubs.contains(&o(v, 0)))?;
        self.delete_where(x, PG_SUBSCRIPTION_REL, 1, |v| subs.contains(&o(v, 0)))?;
        self.delete_where(x, PG_SUBSCRIPTION, 1, |v| subs.contains(&o(v, 0)))?;
        let mut rows = self.rows.clone();
        rows.publication_rel.retain(|r| !prels.contains(&r.oid));
        rows.publication_namespace
            .retain(|r| !pnsps.contains(&r.oid));
        rows.publication.retain(|r| !pubs.contains(&r.oid));
        rows.subscription_rel.retain(|r| !subs.contains(&r.srsubid));
        rows.subscription.retain(|r| !subs.contains(&r.oid));
        x.command_counter_increment()?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `DropSubscription`'s catalog part: the row, its relation states and
    /// its dependencies (stock leaves the comment behind).
    pub fn drop_subscription(
        &self,
        x: &Transaction,
        plan: &DropPlan,
        id: Oid,
    ) -> Result<CatalogSnapshot> {
        let snap = self.drop_publication_objects(x, plan)?;
        self.delete_where(x, PG_DEPEND, 5, |v| {
            (o(v, 0) == PG_SUBSCRIPTION && o(v, 1) == id)
                || (o(v, 3) == PG_SUBSCRIPTION && o(v, 4) == id)
        })?;
        self.delete_where(x, PG_SHDEPEND, 3, |v| {
            o(v, 0) == 0 && o(v, 1) == PG_SUBSCRIPTION && o(v, 2) == id
        })?;
        Ok(snap)
    }

    /// `CreateSubscription`'s row and dependencies.
    pub fn sub_insert(
        &self,
        x: &Transaction,
        s: &NewSubscription,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.subscription_by_oid(i).is_some())?;
        let pubs: Vec<Datum> = (s.publications.iter())
            .map(|p| Datum::from_bytes(p.as_bytes()))
            .collect();
        let row: PgSubscription = w.insert_row(vec![
            ("oid", oid(id)),
            ("subdbid", oid(self.db.oid)),
            ("subskiplsn", Some(Datum::from_i64(0))),
            ("subname", name(&s.name)),
            ("subowner", oid(s.owner)),
            ("subenabled", boolean(s.enabled)),
            ("subbinary", boolean(s.binary)),
            ("substream", ch(s.stream)),
            ("subtwophasestate", ch(s.two_phase)),
            ("subdisableonerr", boolean(s.disable_on_err)),
            ("subpasswordrequired", boolean(s.password_required)),
            ("subrunasowner", boolean(s.run_as_owner)),
            ("subfailover", boolean(s.failover)),
            ("subretaindeadtuples", boolean(s.retain_dead_tuples)),
            ("submaxretention", int4(s.max_retention)),
            ("subretentionactive", boolean(s.retain_dead_tuples)),
            ("subserver", oid(s.server)),
            ("subconninfo", s.conninfo.as_deref().and_then(text)),
            ("subslotname", s.slot_name.as_deref().and_then(name)),
            ("subsynccommit", text(&s.sync_commit)),
            ("subwalrcvtimeout", text(&s.wal_rcv_timeout)),
            ("subpublications", Some(make_array(25, 1, &pubs, -1, b'i'))),
            ("suborigin", text(&s.origin)),
        ])?;
        sub_owner_dep(&w, id, s.owner)?;
        if s.server != 0 {
            w.depend(
                (PG_SUBSCRIPTION, id, 0),
                (crate::PG_FOREIGN_SERVER, s.server, 0),
                b'n',
            )?;
        }
        let mut rows = self.rows.clone();
        rows.subscription.push(row);
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `AlterSubscription`'s update: `edit` sets columns of the row.
    pub fn sub_update(
        &self,
        x: &Transaction,
        id: Oid,
        mut edit: impl FnMut(&mut SubEd),
    ) -> Result<CatalogSnapshot> {
        let new =
            self.update::<PgSubscription>(x, |r| r.oid == id, |_, e| edit(&mut SubEd { e }))?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.subscription, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `AddSubscriptionRelState` / `UpdateSubscriptionRelState`.
    pub fn sub_rel_set(
        &self,
        x: &Transaction,
        subid: Oid,
        relid: Oid,
        state: u8,
        lsn: Option<i64>,
    ) -> Result<CatalogSnapshot> {
        let is = |r: &PgSubscriptionRel| r.srsubid == subid && r.srrelid == relid;
        let mut rows = self.rows.clone();
        if self.rows.subscription_rel.iter().any(is) {
            let new = self.update::<PgSubscriptionRel>(x, is, |_, e| {
                e.set("srsubstate", ch(state));
                e.set("srsublsn", lsn.map(Datum::from_i64));
            })?;
            swap_in(&mut rows.subscription_rel, new, |r| (r.srsubid, r.srrelid));
        } else {
            let w = Writer { snap: self, x };
            rows.subscription_rel.push(w.insert_row(vec![
                ("srsubid", oid(subid)),
                ("srrelid", oid(relid)),
                ("srsubstate", ch(state)),
                ("srsublsn", lsn.map(Datum::from_i64)),
            ])?);
        }
        x.command_counter_increment()?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `RemoveSubscriptionRel` of one relation.
    pub fn sub_rel_delete(
        &self,
        x: &Transaction,
        subid: Oid,
        relid: Oid,
    ) -> Result<CatalogSnapshot> {
        self.delete_where(x, PG_SUBSCRIPTION_REL, 2, |v| {
            o(v, 0) == subid && o(v, 1) == relid
        })?;
        let mut rows = self.rows.clone();
        (rows.subscription_rel).retain(|r| !(r.srsubid == subid && r.srrelid == relid));
        x.command_counter_increment()?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// The `pg_depend` entry of a subscription on its foreign server
    /// (`ALTER SUBSCRIPTION ... SERVER / CONNECTION`).
    pub fn sub_set_server_dep(&self, x: &Transaction, id: Oid, server: Oid) -> Result<()> {
        self.delete_where(x, PG_DEPEND, 7, |v| {
            o(v, 0) == PG_SUBSCRIPTION && o(v, 1) == id && o(v, 3) == crate::PG_FOREIGN_SERVER
        })?;
        if server != 0 {
            let w = Writer { snap: self, x };
            w.depend(
                (PG_SUBSCRIPTION, id, 0),
                (crate::PG_FOREIGN_SERVER, server, 0),
                b'n',
            )?;
        }
        Ok(())
    }
}

/// Column setters for [`CatalogSnapshot::sub_update`].
pub struct SubEd<'a, 'b> {
    e: &'a mut crate::tablecmds::Ed<'b>,
}

impl SubEd<'_, '_> {
    pub fn bool(&mut self, col: &'static str, v: bool) {
        self.e.set(col, boolean(v));
    }
    pub fn char(&mut self, col: &'static str, v: u8) {
        self.e.set(col, ch(v));
    }
    pub fn int(&mut self, col: &'static str, v: i32) {
        self.e.set(col, int4(v));
    }
    pub fn oid(&mut self, col: &'static str, v: Oid) {
        self.e.set(col, oid(v));
    }
    pub fn lsn(&mut self, v: u64) {
        self.e.set("subskiplsn", Some(Datum::from_i64(v as i64)));
    }
    pub fn text(&mut self, col: &'static str, v: Option<&str>) {
        self.e.set(col, v.and_then(text));
    }
    pub fn name(&mut self, col: &'static str, v: Option<&str>) {
        self.e.set(col, v.and_then(name));
    }
    pub fn publications(&mut self, v: &[String]) {
        let pubs: Vec<Datum> = v.iter().map(|p| Datum::from_bytes(p.as_bytes())).collect();
        self.e
            .set("subpublications", Some(make_array(25, 1, &pubs, -1, b'i')));
    }
    pub fn rename(&mut self, v: &str) {
        self.e.set("subname", name(v));
    }
}
