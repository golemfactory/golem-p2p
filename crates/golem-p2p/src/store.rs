//! A bounded store of verified node records.
//!
//! Used as the peer cache inside an endpoint, by [`crate::discovery::MemoryDiscovery`]
//! and by the HTTP directory server. The rules are the same everywhere:
//!
//! * Only [`VerifiedRecord`]s can be stored, so the store never has to trust
//!   whoever handed it the record.
//! * Records are indexed by **every** identity they list and by their iroh
//!   endpoint ID. For each key, the record with the highest `seq` wins. A
//!   record that is older than what is stored for a key does not replace it
//!   (this is what prevents rollback to old endpoint keys or addresses).
//! * An identity is *withdrawn* when the endpoint that last listed it has since
//!   published a newer record without it (for example after switching the
//!   default identity or removing an alias). Withdrawn identities do not
//!   resolve, even though their older record is still signed and unexpired.
//!   When the newer record leaves the store (evicted or expired), the
//!   withdrawn identities' entries go with it, so they cannot resolve again.
//!   An identity resolves to the newest stored record of its endpoint, even
//!   if its own entry is older (evicted, then an older record replayed).
//! * The number of stored entries is bounded. When full, expired entries are
//!   dropped first, then the entries that expire soonest (1 % of the capacity
//!   at once, so that a full store does not scan all entries on every
//!   insert).
//!
//! Nothing here is keyed by an identity in a way that pins it to an endpoint:
//! a newer record for the same identity always replaces the older binding.

use std::{cmp::Reverse, collections::HashMap, hash::Hash, sync::Mutex, time::SystemTime};

use iroh::EndpointId;

use crate::{identity::NodeId, record::VerifiedRecord};

/// Default maximum number of entries per index.
pub const DEFAULT_CAPACITY: usize = 4096;

/// Result of [`RecordStore::insert`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertOutcome {
    /// The record is now the latest for at least one of its keys.
    Updated,
    /// The same record was already stored.
    Unchanged,
    /// Every key already maps to a newer record; nothing was stored.
    Stale,
    /// The record has already expired.
    Expired,
}

/// A bounded, verified record store. See the module documentation.
#[derive(Debug)]
pub struct RecordStore {
    capacity: usize,
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    by_id: HashMap<NodeId, VerifiedRecord>,
    by_endpoint: HashMap<EndpointId, VerifiedRecord>,
}

impl Default for RecordStore {
    fn default() -> Self {
        Self::new(DEFAULT_CAPACITY)
    }
}

enum Slot {
    New,
    Newer,
    Same,
    Older,
}

fn compare(existing: Option<&VerifiedRecord>, rec: &VerifiedRecord) -> Slot {
    match existing {
        None => Slot::New,
        Some(e) if e.seq() < rec.seq() => Slot::Newer,
        Some(e) if e.seq() == rec.seq() && e == rec => Slot::Same,
        // Equal seq with different content: keep the first one seen. Honest
        // nodes never reuse a sequence number.
        Some(_) => Slot::Older,
    }
}

/// Makes room for one more entry: drops expired entries, then the entries
/// that expire soonest. When it has to evict, it evicts 1 % of the capacity
/// more than needed, so that one pass over the map (O(n)) makes room for many
/// inserts instead of one. Returns the removed records.
fn make_room<K: Eq + Hash + Copy>(
    map: &mut HashMap<K, VerifiedRecord>,
    capacity: usize,
    now: SystemTime,
) -> Vec<VerifiedRecord> {
    let mut removed = Vec::new();
    if map.len() < capacity {
        return removed;
    }
    remove_expired(map, now, &mut removed);
    if map.len() < capacity {
        return removed;
    }
    let mut by_expiry: Vec<(SystemTime, K)> =
        map.iter().map(|(k, r)| (r.expires_at(), *k)).collect();
    let evict = (map.len() - capacity + 1 + capacity / 100).min(by_expiry.len());
    by_expiry.select_nth_unstable_by_key(evict - 1, |(t, _)| *t);
    removed.extend(by_expiry[..evict].iter().filter_map(|(_, k)| map.remove(k)));
    removed
}

fn remove_expired<K>(
    map: &mut HashMap<K, VerifiedRecord>,
    now: SystemTime,
    removed: &mut Vec<VerifiedRecord>,
) {
    map.retain(|_, r| {
        let expired = r.is_expired_at(now);
        if expired {
            removed.push(r.clone());
        }
        !expired
    });
}

/// Returns `true` if `latest`, the newest record of `rec`'s endpoint,
/// withdraws `id` from the older `rec`.
fn withdraws(latest: &VerifiedRecord, rec: &VerifiedRecord, id: &NodeId) -> bool {
    latest.endpoint_id() == rec.endpoint_id() && latest.seq() > rec.seq() && !latest.contains(id)
}

/// Endpoint records that leave the endpoint index (evicted or expired) take
/// the identities they withdrew with them: without the newer record,
/// `resolve` could not tell that the older record's identity was withdrawn,
/// and it would resolve again.
fn drop_withdrawn(by_id: &mut HashMap<NodeId, VerifiedRecord>, left: &[VerifiedRecord]) {
    if left.is_empty() {
        return;
    }
    let left: HashMap<EndpointId, &VerifiedRecord> =
        left.iter().map(|r| (r.endpoint_id(), r)).collect();
    by_id.retain(|id, rec| {
        !left
            .get(&rec.endpoint_id())
            .is_some_and(|latest| withdraws(latest, rec, id))
    });
}

impl Inner {
    /// See [`RecordStore::resolve_at`].
    fn resolve(&self, id: &NodeId, now: SystemTime) -> Option<&VerifiedRecord> {
        let rec = self.by_id.get(id)?;
        if rec.is_expired_at(now) {
            return None;
        }
        // The endpoint's newest record decides: it withdraws the identity,
        // or it is the record to use. (The identity's entry can be older
        // when it was evicted and an older record was replayed since.)
        if let Some(latest) = self.by_endpoint.get(&rec.endpoint_id())
            && latest.seq() > rec.seq()
        {
            if withdraws(latest, rec, id) || latest.is_expired_at(now) {
                return None;
            }
            return Some(latest);
        }
        Some(rec)
    }
}

/// Order of records in a neighbours query: the Hamming distance of the
/// record's closest identity, then the higher node ID first (as ya-relay's
/// server orders them).
pub(crate) type NeighbourKey = (u32, Reverse<NodeId>);

/// The [`NeighbourKey`] of a record with identities `ids` in a neighbours
/// query for `base`. `None` if `ids` is empty.
pub(crate) fn neighbour_key<'a>(
    base: &NodeId,
    ids: impl IntoIterator<Item = &'a NodeId>,
) -> Option<NeighbourKey> {
    ids.into_iter()
        .map(|id| (base.hamming_distance(id), Reverse(*id)))
        .min()
}

impl RecordStore {
    /// Creates a store holding at most `capacity` identities and `capacity`
    /// endpoints.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            inner: Mutex::default(),
        }
    }

    /// Inserts a verified record, applying the sequence number rules.
    pub fn insert(&self, rec: &VerifiedRecord) -> InsertOutcome {
        self.insert_at(rec, SystemTime::now())
    }

    /// Like [`Self::insert`], at a given time.
    pub fn insert_at(&self, rec: &VerifiedRecord, now: SystemTime) -> InsertOutcome {
        if rec.is_expired_at(now) {
            return InsertOutcome::Expired;
        }
        let mut inner = self.inner.lock().expect("poisoned");
        let mut updated = false;
        let mut same = false;

        let ep = rec.endpoint_id();
        match compare(inner.by_endpoint.get(&ep), rec) {
            Slot::New => {
                let left = make_room(&mut inner.by_endpoint, self.capacity, now);
                drop_withdrawn(&mut inner.by_id, &left);
                inner.by_endpoint.insert(ep, rec.clone());
                updated = true;
            }
            Slot::Newer => {
                inner.by_endpoint.insert(ep, rec.clone());
                updated = true;
            }
            Slot::Same => same = true,
            Slot::Older => {}
        }
        for id in rec.identities() {
            match compare(inner.by_id.get(id), rec) {
                Slot::New => {
                    make_room(&mut inner.by_id, self.capacity, now);
                    inner.by_id.insert(*id, rec.clone());
                    updated = true;
                }
                Slot::Newer => {
                    inner.by_id.insert(*id, rec.clone());
                    updated = true;
                }
                Slot::Same => same = true,
                Slot::Older => {}
            }
        }
        if updated {
            InsertOutcome::Updated
        } else if same {
            InsertOutcome::Unchanged
        } else {
            InsertOutcome::Stale
        }
    }

    /// Returns the current record for an identity, unless it expired or was
    /// withdrawn by a newer record of the same endpoint.
    pub fn resolve(&self, id: &NodeId) -> Option<VerifiedRecord> {
        self.resolve_at(id, SystemTime::now())
    }

    /// Like [`Self::resolve`], at a given time.
    pub fn resolve_at(&self, id: &NodeId, now: SystemTime) -> Option<VerifiedRecord> {
        let inner = self.inner.lock().expect("poisoned");
        inner.resolve(id, now).cloned()
    }

    /// Returns the records of the `count` nodes closest to `id`, closest
    /// first, leaving out the record that lists `id` itself. The neighbours
    /// of a node as ya-relay chooses them: the distance is the Hamming
    /// distance between node IDs ([`NodeId::hamming_distance`]), a record's
    /// distance that of its closest identity, and ties go to the higher node
    /// ID. Only identities that [`Self::resolve`] to the record count, so
    /// withdrawn identities and old records of a moved identity are never
    /// returned.
    ///
    /// The store has no limit of its own on `count`; the directory caps it
    /// at [`crate::discovery::MAX_NEIGHBOURS`].
    pub fn neighbours(&self, id: &NodeId, count: usize) -> Vec<VerifiedRecord> {
        self.neighbours_at(id, count, SystemTime::now())
    }

    /// Like [`Self::neighbours`], at a given time.
    pub fn neighbours_at(&self, id: &NodeId, count: usize, now: SystemTime) -> Vec<VerifiedRecord> {
        if count == 0 {
            return Vec::new();
        }
        let inner = self.inner.lock().expect("poisoned");
        let mut found: Vec<(NeighbourKey, &VerifiedRecord)> = inner
            .by_endpoint
            .values()
            // A record without addresses is a node that has shut down.
            .filter(|rec| !rec.is_expired_at(now) && !rec.contains(id) && rec.has_addresses())
            .filter_map(|rec| {
                let current = rec.identities().iter().filter(|i| {
                    inner.resolve(i, now).is_some_and(|r| {
                        r.endpoint_id() == rec.endpoint_id() && r.seq() == rec.seq()
                    })
                });
                neighbour_key(id, current).map(|key| (key, rec))
            })
            .collect();
        if found.len() > count {
            found.select_nth_unstable_by_key(count - 1, |(key, _)| *key);
            found.truncate(count);
        }
        found.sort_unstable_by_key(|(key, _)| *key);
        found.into_iter().map(|(_, rec)| rec.clone()).collect()
    }

    /// Returns the latest record published by an endpoint.
    pub fn by_endpoint(&self, ep: &EndpointId) -> Option<VerifiedRecord> {
        let inner = self.inner.lock().expect("poisoned");
        inner
            .by_endpoint
            .get(ep)
            .filter(|r| !r.is_expired_at(SystemTime::now()))
            .cloned()
    }

    /// Removes expired entries.
    pub fn prune(&self) {
        let now = SystemTime::now();
        let mut inner = self.inner.lock().expect("poisoned");
        let mut left = Vec::new();
        remove_expired(&mut inner.by_endpoint, now, &mut left);
        drop_withdrawn(&mut inner.by_id, &left);
        inner.by_id.retain(|_, r| !r.is_expired_at(now));
    }

    /// Returns the number of identities and endpoints stored.
    pub fn len(&self) -> (usize, usize) {
        let inner = self.inner.lock().expect("poisoned");
        (inner.by_id.len(), inner.by_endpoint.len())
    }

    /// Returns `true` if nothing is stored.
    pub fn is_empty(&self) -> bool {
        self.len() == (0, 0)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use iroh::SecretKey;

    use super::*;
    use crate::{
        record::{NodeRecord, RECORD_VERSION, sign_record},
        signer::InMemorySigner,
    };

    struct Node {
        key: SecretKey,
        signer: InMemorySigner,
        seq: u64,
        /// Direct addresses of the records; none: a withdrawn node.
        addrs: Vec<std::net::SocketAddr>,
    }

    impl Node {
        fn new(signer: &InMemorySigner) -> Self {
            Self {
                key: SecretKey::generate(),
                signer: signer.clone(),
                seq: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_micros() as u64,
                addrs: vec![([127, 0, 0, 1], 1).into()],
            }
        }

        async fn record(&mut self, ids: &[NodeId], ttl: u64) -> VerifiedRecord {
            self.seq += 1;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let r = NodeRecord {
                version: RECORD_VERSION,
                seq: self.seq,
                expires_at: now + ttl,
                instance_id: [0; 16],
                endpoint_id: *self.key.public().as_bytes(),
                default_id: ids[0],
                identities: ids.to_vec(),
                relay_urls: vec![],
                direct_addrs: self.addrs.clone(),
            };
            sign_record(&r, &self.key, &self.signer).await.unwrap()
        }
    }

    #[tokio::test]
    async fn newer_replaces_older_never_reverse() {
        let s = InMemorySigner::new();
        let a = s.generate();
        let mut n = Node::new(&s);
        let r1 = n.record(&[a], 3600).await;
        let r2 = n.record(&[a], 3600).await;
        let store = RecordStore::default();
        assert_eq!(store.insert(&r1), InsertOutcome::Updated);
        assert_eq!(store.insert(&r2), InsertOutcome::Updated);
        assert_eq!(store.insert(&r1), InsertOutcome::Stale);
        assert_eq!(store.insert(&r2), InsertOutcome::Unchanged);
        assert_eq!(store.resolve(&a), Some(r2));
    }

    #[tokio::test]
    async fn identity_moves_to_new_endpoint() {
        // Restart with a fresh endpoint key: the newer record wins and the old
        // endpoint is not reachable through the identity any more.
        let s = InMemorySigner::new();
        let a = s.generate();
        let mut old = Node::new(&s);
        let r_old = old.record(&[a], 3600).await;
        let mut new = Node::new(&s);
        new.seq = old.seq + 10;
        let r_new = new.record(&[a], 3600).await;
        let store = RecordStore::default();
        store.insert(&r_old);
        store.insert(&r_new);
        assert_eq!(store.resolve(&a).unwrap().endpoint_id(), new.key.public());
        // Replaying the old record does not roll the binding back. (It is
        // still the newest record of the old endpoint key, hence `Unchanged`.)
        assert_ne!(store.insert(&r_old), InsertOutcome::Updated);
        assert_eq!(store.resolve(&a).unwrap().endpoint_id(), new.key.public());
    }

    #[tokio::test]
    async fn switch_default_and_back_withdraws_correctly() {
        let s = InMemorySigner::new();
        let (a, b) = (s.generate(), s.generate());
        let mut n = Node::new(&s);
        let store = RecordStore::default();
        let r1 = n.record(&[a], 3600).await;
        store.insert(&r1);
        assert!(store.resolve(&a).is_some());
        assert!(store.resolve(&b).is_none());

        // A -> B: a is withdrawn by the same endpoint's newer record.
        let r2 = n.record(&[b], 3600).await;
        store.insert(&r2);
        assert!(store.resolve(&a).is_none());
        assert_eq!(store.resolve(&b), Some(r2.clone()));

        // B -> A: a is back, b withdrawn.
        let r3 = n.record(&[a], 3600).await;
        store.insert(&r3);
        assert_eq!(store.resolve(&a), Some(r3.clone()));
        assert!(store.resolve(&b).is_none());

        // Out-of-order delivery of r2 changes nothing.
        assert_ne!(store.insert(&r2), InsertOutcome::Updated);
        assert!(store.resolve(&b).is_none());
        assert_eq!(store.resolve(&a), Some(r3));

        // Default switch keeping the old identity as an alias.
        let r4 = n.record(&[b, a], 3600).await;
        store.insert(&r4);
        assert_eq!(store.resolve(&a), Some(r4.clone()));
        assert_eq!(store.resolve(&b).unwrap().default_id(), b);
    }

    #[tokio::test]
    async fn replay_does_not_restore_withdrawn_identity() {
        // Anyone holding the old signed record can replay it; the identity it
        // lists stays withdrawn, in a store that saw the withdrawal and in one
        // that receives the records out of order.
        let s = InMemorySigner::new();
        let (a, b) = (s.generate(), s.generate());
        let mut n = Node::new(&s);
        let r1 = n.record(&[a], 3600).await;
        let r2 = n.record(&[b], 3600).await;

        let store = RecordStore::default();
        store.insert(&r1);
        store.insert(&r2);
        assert!(store.resolve(&a).is_none());
        for _ in 0..2 {
            assert_ne!(store.insert(&r1), InsertOutcome::Updated);
            assert!(store.resolve(&a).is_none());
            assert_eq!(store.resolve(&b), Some(r2.clone()));
        }

        // Out of order, `a` gets an entry (nothing newer is stored under
        // it), but the endpoint's newer record still withdraws it.
        let store = RecordStore::default();
        store.insert(&r2);
        store.insert(&r1);
        assert!(store.resolve(&a).is_none());
        assert_eq!(store.resolve(&b), Some(r2));
    }

    #[tokio::test]
    async fn evicting_the_withdrawing_record_keeps_the_identity_withdrawn() {
        // The endpoint's newest record is what marks `a` as withdrawn. When
        // other records push it out of the endpoint index, the old record
        // listing `a` must not resolve again (here it would for 50 minutes).
        let s = InMemorySigner::new();
        let (a, b) = (s.generate(), s.generate());
        let mut n = Node::new(&s);
        let r1 = n.record(&[a], 3000).await;
        let r2 = n.record(&[b], 600).await;
        let store = RecordStore::new(8);
        store.insert(&r1);
        store.insert(&r2);
        assert!(store.resolve(&a).is_none());
        for _ in 0..8 {
            let id = s.generate();
            let mut other = Node::new(&s);
            store.insert(&other.record(&[id], 1800).await);
        }
        assert!(
            store.by_endpoint(&n.key.public()).is_none(),
            "r2 was not evicted"
        );
        assert!(store.resolve(&a).is_none());
    }

    #[tokio::test]
    async fn replay_does_not_roll_back_an_evicted_identity_entry() {
        // The endpoint's newest record r3 lists a and b. When the entry of
        // one of them is evicted and an older record listing it (with older
        // addresses) is replayed, it must resolve to r3.
        let s = InMemorySigner::new();
        let (a, b) = (s.generate(), s.generate());
        let mut n = Node::new(&s);
        let older_a = n.record(&[a], 600).await;
        let older_b = n.record(&[b], 600).await;
        let r3 = n.record(&[a, b], 600).await;
        let store = RecordStore::new(4);
        store.insert(&r3);
        let x: Vec<_> = (0..3).map(|_| s.generate()).collect();
        store.insert(&Node::new(&s).record(&x, 3600).await);
        let (evicted, older) = match (store.resolve(&a), store.resolve(&b)) {
            (None, Some(_)) => (a, older_a),
            (Some(_), None) => (b, older_b),
            other => panic!("expected one of a and b evicted: {other:?}"),
        };
        assert_eq!(store.by_endpoint(&n.key.public()), Some(r3.clone()));
        assert_eq!(store.insert(&older), InsertOutcome::Updated);
        assert_eq!(store.resolve(&evicted), Some(r3));
    }

    #[tokio::test]
    async fn bounded() {
        let s = InMemorySigner::new();
        let store = RecordStore::new(8);
        for i in 0..50u64 {
            let id = s.generate();
            let mut n = Node::new(&s);
            let r = n.record(&[id], 600 + i).await;
            store.insert(&r);
            let (ids, eps) = store.len();
            assert!(ids <= 8 && eps <= 8);
        }
        // Soonest-expiring entries were evicted; the latest ones remain.
        assert_eq!(store.len(), (8, 8));
    }

    #[tokio::test]
    async fn eviction_in_batches_keeps_latest_expiring() {
        let s = InMemorySigner::new();
        let store = RecordStore::new(200);
        let mut recs = Vec::new();
        for i in 0..230u64 {
            let id = s.generate();
            let mut n = Node::new(&s);
            recs.push((id, n.record(&[id], 600 + i).await));
        }
        for (_, r) in &recs {
            store.insert(r);
            let (ids, eps) = store.len();
            assert!(ids <= 200 && eps <= 200);
        }
        // Each eviction makes room for 1 % of the capacity at once.
        let (ids, _) = store.len();
        assert!(ids >= 196, "{ids}");
        // Only the soonest-expiring records were evicted.
        let kept: Vec<bool> = recs
            .iter()
            .map(|(id, _)| store.resolve(id).is_some())
            .collect();
        let first_kept = kept.iter().position(|k| *k).unwrap();
        assert!(kept[first_kept..].iter().all(|k| *k), "{kept:?}");
    }

    /// The order of a neighbours query, computed independently: distance of
    /// the closest of `ids`, ties to the higher node ID.
    fn by_distance(
        base: NodeId,
        mut recs: Vec<(Vec<NodeId>, VerifiedRecord)>,
    ) -> Vec<VerifiedRecord> {
        recs.sort_by_key(|(ids, _)| {
            ids.iter()
                .map(|id| (base.hamming_distance(id), Reverse(*id)))
                .min()
                .unwrap()
        });
        recs.into_iter().map(|(_, r)| r).collect()
    }

    #[tokio::test]
    async fn neighbours_closest_first_without_self() {
        let s = InMemorySigner::new();
        let store = RecordStore::default();
        let mut recs = Vec::new();
        for _ in 0..40 {
            let (a, b) = (s.generate(), s.generate());
            let r = Node::new(&s).record(&[a, b], 600).await;
            store.insert(&r);
            recs.push((vec![a, b], r));
        }
        let (base_ids, base_rec) = recs.remove(0);
        let base = base_ids[1];
        let expected = by_distance(base, recs);

        assert_eq!(store.neighbours(&base, 10), expected[..10]);
        // At most what is stored, never the record listing `base`.
        let all = store.neighbours(&base, 100);
        assert_eq!(all, expected);
        assert!(!all.contains(&base_rec));
        assert!(store.neighbours(&base, 0).is_empty());
        // A node ID the store does not know has neighbours too.
        let stranger = s.generate();
        assert_eq!(store.neighbours(&stranger, 41).len(), 40);
    }

    #[tokio::test]
    async fn neighbours_count_only_current_identities() {
        let s = InMemorySigner::new();
        let store = RecordStore::default();
        let mut recs = Vec::new();
        for _ in 0..30 {
            let id = s.generate();
            let r = Node::new(&s).record(&[id], 600).await;
            store.insert(&r);
            recs.push((vec![id], r));
        }

        // `a` is withdrawn (its node switched to `b`): it must not make the
        // node the closest neighbour of `a`, at distance 0.
        let (a, b) = (s.generate(), s.generate());
        let mut switched = Node::new(&s);
        store.insert(&switched.record(&[a], 600).await);
        let r2 = switched.record(&[b], 600).await;
        store.insert(&r2);

        // `c` moved to a new endpoint: only the new endpoint's record counts.
        let c = s.generate();
        let old = Node::new(&s).record(&[c], 600).await;
        let mut new_node = Node::new(&s);
        new_node.seq += 10_000;
        let new = new_node.record(&[c], 600).await;
        store.insert(&old);
        store.insert(&new);

        let found = store.neighbours(&a, 100);
        recs.push((vec![b], r2.clone()));
        recs.push((vec![c], new.clone()));
        assert_eq!(found, by_distance(a, recs));
        assert!(!found.contains(&old));
    }

    #[tokio::test]
    async fn neighbours_leave_out_withdrawn_nodes() {
        let s = InMemorySigner::new();
        let base = s.generate();
        let (a, b) = (s.generate(), s.generate());
        let mut na = Node::new(&s);
        let mut nb = Node::new(&s);
        let store = RecordStore::new(16);
        store.insert(&na.record(&[a], 600).await);
        let rb = nb.record(&[b], 600).await;
        store.insert(&rb);
        assert_eq!(store.neighbours(&base, 8).len(), 2);

        // `a` shuts down: its newest record has no addresses.
        na.addrs.clear();
        let gone = na.record(&[a], 60).await;
        assert!(!gone.has_addresses());
        store.insert(&gone);
        assert_eq!(store.neighbours(&base, 8), vec![rb]);
        // A lookup still answers, with the record that cannot be dialled.
        assert_eq!(store.resolve(&a), Some(gone));
    }

    #[tokio::test]
    async fn neighbours_leave_out_expired_records() {
        let s = InMemorySigner::new();
        let store = RecordStore::default();
        let (a, b) = (s.generate(), s.generate());
        store.insert(&Node::new(&s).record(&[a], 60).await);
        store.insert(&Node::new(&s).record(&[b], 3600).await);
        let base = s.generate();
        assert_eq!(store.neighbours(&base, 5).len(), 2);
        let later = SystemTime::now() + Duration::from_secs(600);
        let found = store.neighbours_at(&base, 5, later);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].default_id(), b);
    }

    #[test]
    fn neighbour_ties_go_to_the_higher_node_id() {
        let base = NodeId::from_bytes([0; 20]);
        let id = |last: u8| {
            let mut bytes = [0; 20];
            bytes[19] = last;
            NodeId::from_bytes(bytes)
        };
        // 0b01 and 0b10 are both one bit away; 0b11 two.
        let mut keys = [
            neighbour_key(&base, &[id(0b01)]),
            neighbour_key(&base, &[id(0b11)]),
            neighbour_key(&base, &[id(0b10)]),
        ];
        keys.sort();
        let order: Vec<_> = keys.iter().map(|k| k.unwrap().1.0).collect();
        assert_eq!(order, [id(0b10), id(0b01), id(0b11)]);
        // A record is as close as its closest identity.
        assert_eq!(
            neighbour_key(&base, &[id(0b11), id(0b01)]),
            Some((1, Reverse(id(0b01))))
        );
        assert_eq!(neighbour_key(&base, &[]), None);
    }

    #[tokio::test]
    async fn expired_not_resolved() {
        let s = InMemorySigner::new();
        let a = s.generate();
        let mut n = Node::new(&s);
        let r = n.record(&[a], 60).await;
        let store = RecordStore::default();
        store.insert(&r);
        let later = SystemTime::now() + Duration::from_secs(3600);
        assert!(store.resolve_at(&a, later).is_none());
        assert_eq!(store.insert_at(&r, later), InsertOutcome::Expired);
    }
}
