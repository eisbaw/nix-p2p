//! [`FloorStore`] - the bounded, fail-closed anti-rollback floor the directory keeps across
//! queries. It wraps the frozen [`peer_fabric::ProviderRecordSet`] validation oracle with a
//! hard entry cap, monotonic per-slot expiry guards (`guard_until`), and TTL sweep.
//!
//! ## Fail-closed capacity bound
//!
//! `slot_count()` is capped at [`DEFAULT_STORE_CAP`] (4096). Refreshes and withdrawals for
//! already-tracked `(key, provider)` slots never grow the set and are always processed. When a
//! NEW slot arrives at capacity, expired guards (`guard_until <= now`) are swept first. If all
//! retained slots are still live (unexpired active floors or live tombstones), the store FAILS
//! CLOSED and refuses the new slot rather than evicting a live guard — preventing an attacker
//! from flooding distinct keys to evict a floor and replay a rolled-back or withdrawn record.
//!
//! Each slot retains `guard_until = max(observed expiry)` so a newer sequence with a shorter
//! refresh TTL cannot be swept while an older lower-sequence record is still unexpired.
//! A fresh assertion can reuse its slot after that guard expires, just as on reload.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use libp2p::PeerId;
use peer_fabric::{
    ContentKey, NodeId, ProviderAssertion, ProviderRecord, ProviderRecordSet, SlotFloor,
};

use crate::directory::{Admitted, admit};
use crate::persist;

/// The hard cap on `(key, provider)` slots the consumer floor retains. A slot is a few
/// fixed fields plus <= 4 small offers (worst case ~324 bytes in the frozen record), so
/// 4096 slots is a few MB of headroom - generous for honest use, and a firm ceiling an
/// attacker flooding distinct keys cannot breach. It is a BACKEND policy number (not a
/// frozen wire rule), tunable here without touching the oracle.
pub const DEFAULT_STORE_CAP: usize = 4096;

/// Extract `(sequence, expiry)` from a [`SlotFloor`].
fn floor_seq_and_expiry(floor: &SlotFloor) -> (u64, u64) {
    match floor {
        SlotFloor::Active(record) => (record.sequence, record.expiry),
        SlotFloor::Withdrawn { sequence, expiry } => (*sequence, *expiry),
    }
}

/// Snapshot used only to skip stale replicas. Admission checks the live floor again.
#[derive(Clone, Debug)]
pub struct ReplicaGuard {
    until: u64,
    floor: Arc<SlotFloor>,
}

impl ReplicaGuard {
    pub(crate) fn accepts(&self, assertion: &ProviderAssertion, now: u64) -> bool {
        if self.until <= now || assertion.sequence() > floor_seq_and_expiry(&self.floor).0 {
            return true;
        }
        // Only byte-identical positive re-fetches may tie the stored sequence.
        // A known withdrawal need not stop the search for a newer positive.
        matches!((&*self.floor,assertion),
            (SlotFloor::Active(record),ProviderAssertion::Provide(incoming)) if record == incoming)
    }
}

/// A capacity refusal can coexist with useful records from the same lookup.
/// Keep that information until the directory rechecks expiry after persistence.
#[derive(Default)]
pub(crate) struct BatchAdmission {
    pub(crate) records: Vec<ProviderRecord>,
    pub(crate) capacity_refused: bool,
    swept: bool,
    dirty: bool,
}

/// The bounded, fail-closed anti-rollback floor. Wraps the frozen [`ProviderRecordSet`] and
/// per-slot monotonic expiry guards, with optional on-disk durability: when a `path` is
/// configured, the floor is loaded (with TTL sweep and cap enforcement) at construction and
/// re-flushed whenever it advances, so a restarted consumer still rejects a rolled-back record.
pub struct FloorStore {
    inner: ProviderRecordSet,
    /// Per-slot monotonic guard deadline (`max` observed expiry across all accepted assertions
    /// for `(key, provider)`). A slot is eligible for TTL sweep only once `guard_until <= now`,
    /// so a shorter-TTL refresh cannot allow an older longer-lived record to roll back the floor.
    guard_until: HashMap<(ContentKey, NodeId), u64>,
    cap: usize,
    /// The durable-floor file, or `None` for an in-memory (session-scoped) floor.
    path: Option<PathBuf>,
    /// Whether the durable floor can be established at all. `false` ONLY ever in DURABLE
    /// mode, when the required floor was unreadable at construction or a persist now
    /// repeatedly fails; while `false` no record is surfaced (fail-closed - see [`Self::admit_batch`]).
    /// An in-memory floor is always available: session-fresh is its contract.
    floor_available: bool,
    /// Consecutive failed floor persists. A single transient write failure is retried
    /// (the in-memory floor still guards this session); [`PERSIST_FAILURES_TO_DISABLE`]
    /// in a row fail-close the store.
    persist_failures: u32,
    #[cfg(test)]
    pub(crate) save_attempts: usize,
    #[cfg(test)]
    pub(crate) expiry_sweeps: usize,
    #[cfg(test)]
    pub(crate) pause_save: Option<(
        tokio::sync::oneshot::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
}

/// How many CONSECUTIVE floor-persist failures disable admission in durable mode. The
/// first failure withholds the batch but allows one retry of the full snapshot.
const PERSIST_FAILURES_TO_DISABLE: u32 = 2;

impl FloorStore {
    /// A bounded, IN-MEMORY floor at [`DEFAULT_STORE_CAP`] (no cross-restart durability).
    pub fn new() -> Self {
        Self::with_cap(DEFAULT_STORE_CAP)
    }

    /// A bounded in-memory floor with an explicit cap (tests drive a small cap to prove
    /// the bound). A cap of 0 is nonsensical for a floor that must hold at least the slot
    /// it just admitted, so it is raised to 1.
    pub fn with_cap(cap: usize) -> Self {
        FloorStore {
            inner: ProviderRecordSet::new(),
            guard_until: HashMap::new(),
            cap: cap.max(1),
            path: None,
            floor_available: true,
            persist_failures: 0,
            #[cfg(test)]
            save_attempts: 0,
            #[cfg(test)]
            expiry_sweeps: 0,
            #[cfg(test)]
            pause_save: None,
        }
    }

    /// A bounded floor DURABLY backed by `path`: any existing floor is loaded (with TTL sweep
    /// against current Unix time and cap enforcement so an oversized file cannot bypass `cap`
    /// at startup), and every advance is re-flushed. An ABSENT file is first creation (an empty
    /// floor); a file that EXISTS but cannot be read fails CLOSED - the whole floor is unknown,
    /// so the store refuses to admit any record for the rest of the session rather than silently
    /// restarting from an empty floor and accepting an older still-valid record.
    pub fn durable(path: PathBuf, cap: usize) -> Self {
        Self::durable_at(path, cap, crate::unix_now())
    }

    /// Reload a durable floor using an explicit `now` timestamp for deterministic TTL sweep
    /// and startup cap enforcement.
    pub(crate) fn durable_at(path: PathBuf, cap: usize, now: u64) -> Self {
        let mut store = FloorStore {
            inner: ProviderRecordSet::new(),
            guard_until: HashMap::new(),
            cap: cap.max(1),
            path: Some(path.clone()),
            floor_available: true,
            persist_failures: 0,
            #[cfg(test)]
            save_attempts: 0,
            #[cfg(test)]
            expiry_sweeps: 0,
            #[cfg(test)]
            pause_save: None,
        };
        match persist::load_floors(&path) {
            Ok(floors) => {
                // Sweep expired floors and deduplicate by (key, provider), retaining the
                // highest sequence and maximum observed expiry guard.
                let mut dedup: HashMap<(ContentKey, NodeId), (SlotFloor, u64, u64)> =
                    HashMap::new();
                for (key, provider, floor) in floors {
                    let (seq, exp) = floor_seq_and_expiry(&floor);
                    if exp <= now {
                        continue;
                    }
                    dedup
                        .entry((key, provider))
                        .and_modify(|(cur_floor, cur_seq, cur_guard)| {
                            *cur_guard = (*cur_guard).max(exp);
                            if seq > *cur_seq {
                                *cur_floor = floor.clone();
                                *cur_seq = seq;
                            }
                        })
                        .or_insert((floor, seq, exp));
                }
                let mut live: Vec<((ContentKey, NodeId), SlotFloor, u64, u64)> = dedup
                    .into_iter()
                    .map(|(slot, (floor, seq, guard))| (slot, floor, seq, guard))
                    .collect();
                if live.len() > store.cap {
                    let dropped = live.len() - store.cap;
                    tracing::warn!(
                        total = live.len(),
                        cap = store.cap,
                        dropped,
                        path = %path.display(),
                        "durable provider-floor file exceeded entry cap on reload; retaining longest-lived guards"
                    );
                    live.sort_unstable_by(|a, b| {
                        b.3.cmp(&a.3)
                            .then_with(|| b.2.cmp(&a.2))
                            .then_with(|| a.0.0.as_bytes().cmp(b.0.0.as_bytes()))
                            .then_with(|| a.0.1.as_bytes().cmp(b.0.1.as_bytes()))
                    });
                    live.truncate(store.cap);
                }
                for ((key, provider), floor, _seq, guard) in live {
                    store.inner.restore_floor(key, provider, floor);
                    store.guard_until.insert((key, provider), guard);
                }
            }
            Err(why) => {
                tracing::error!(%why, path = %path.display(), "could not read the durable provider floor; refusing to admit records until restart");
                store.floor_available = false;
            }
        }
        store
    }

    pub(crate) fn replica_guard(&self, key: &ContentKey, peer: &PeerId) -> Option<ReplicaGuard> {
        let provider = crate::keys::node_id_of_peer_id(peer)?;
        Some(ReplicaGuard {
            until: *self.guard_until.get(&(*key, provider))?,
            floor: Arc::new(self.inner.slot_floor(key, &provider)?),
        })
    }

    /// Apply one complete fanout under exclusive ownership. A failed save
    /// withholds the batch. Retry a dirty snapshot even on an idempotent read.
    pub(crate) fn admit_batch(
        &mut self,
        assertions: impl IntoIterator<Item = (PeerId, ProviderAssertion)>,
        now: u64,
    ) -> Option<BatchAdmission> {
        if !self.floor_available {
            return None;
        }
        let mut batch = BatchAdmission {
            dirty: self.persist_failures != 0,
            ..Default::default()
        };
        for (peer, assertion) in assertions {
            if let Some(record) = self.apply(peer, assertion, now, &mut batch) {
                batch.records.push(record);
            }
        }
        if self.path.is_some() && batch.dirty {
            self.persist();
        }
        (self.persist_failures == 0).then_some(batch)
    }

    #[cfg(test)]
    pub(crate) fn admit(
        &mut self,
        peer: PeerId,
        assertion: ProviderAssertion,
        now: u64,
    ) -> Option<ProviderRecord> {
        self.admit_batch([(peer, assertion)], now)?.records.pop()
    }

    fn apply(
        &mut self,
        peer: PeerId,
        assertion: ProviderAssertion,
        now: u64,
        batch: &mut BatchAdmission,
    ) -> Option<ProviderRecord> {
        let key = *assertion.key();
        let provider = *assertion.provider();
        let expiry = assertion.expiry();

        // A restarted producer may have reclaimed this sequence counter.
        // Expiry of the latest assertion alone is insufficient to reset it.
        if expiry > now
            && self
                .guard_until
                .get(&(key, provider))
                .is_some_and(|until| *until <= now)
        {
            self.guard_until.remove(&(key, provider));
            batch.dirty |= self.inner.remove_slot(&key, &provider);
        }
        let is_existing = self.inner.contains_slot(&key, &provider);
        // Every retained slot has one guard. Counting them is constant time,
        // whereas slot_count() sums every key's provider set. The batch shares
        // a single timestamp so a second scan cannot reclaim any more slots.
        if !is_existing && self.guard_until.len() >= self.cap {
            if !batch.swept {
                batch.dirty |= self.sweep_expired(now);
                batch.swept = true;
            }
            if self.guard_until.len() >= self.cap {
                if !batch.capacity_refused
                    && expiry > now
                    && matches!(assertion, ProviderAssertion::Provide(_))
                    && crate::directory::valid_source_and_ttl(peer, &assertion, now)
                {
                    batch.capacity_refused = true;
                    tracing::warn!(%peer, cap = self.cap, "provider floor full, refusing new slot to preserve live guards");
                }
                return None;
            }
        }

        let Admitted {
            record,
            floor_advanced,
        } = admit(&mut self.inner, peer, assertion, now);

        // Advance the per-slot monotonic expiry guard only when the assertion was accepted
        // (Applied, Withdrawn, or Idempotent), never on a rejected spoof/replay/over-cap input.
        if (floor_advanced || record.is_some()) && self.inner.contains_slot(&key, &provider) {
            let guard = self.guard_until.entry((key, provider)).or_insert(0);
            *guard = (*guard).max(expiry);
        }

        batch.dirty |= floor_advanced;
        record
    }

    /// Reclaim every slot whose monotonic expiry guard has elapsed (`guard_until <= now`).
    /// Never evicts a live active floor or live tombstone.
    fn sweep_expired(&mut self, now: u64) -> bool {
        #[cfg(test)]
        {
            self.expiry_sweeps += 1;
        }
        let expired: Vec<(ContentKey, NodeId)> = self
            .guard_until
            .iter()
            .filter_map(|(slot, &until)| (until <= now).then_some(*slot))
            .collect();
        let mut removed = false;
        for (key, provider) in expired {
            self.guard_until.remove(&(key, provider));
            if self.inner.remove_slot(&key, &provider) {
                removed = true;
            }
        }
        removed
    }

    /// Flush the full (bounded) floor to disk atomically. Called only when a `path` is
    /// set and the floor changed. A failed flush is logged; one is tolerated as
    /// transient, but `PERSIST_FAILURES_TO_DISABLE` in a row mark the floor unavailable
    /// (the caller then refuses admission, above).
    fn persist(&mut self) {
        let Some(path) = &self.path else {
            return;
        };
        // Preserve signed active bytes verbatim. A same-sequence tombstone
        // after the active row retains only the replay floor beyond its TTL.
        // On reload the first row wins ties while both extend the guard.
        let mut floors = self.inner.export_floors();
        let guards: Vec<_> = floors
            .iter()
            .filter_map(|(key, provider, floor)| {
                let (sequence, expiry) = floor_seq_and_expiry(floor);
                let until = *self.guard_until.get(&(*key, *provider))?;
                (until > expiry).then_some((
                    *key,
                    *provider,
                    SlotFloor::Withdrawn {
                        sequence,
                        expiry: until,
                    },
                ))
            })
            .collect();
        floors.extend(guards);
        #[cfg(test)]
        {
            self.save_attempts += 1;
            if let Some((started, release)) = self.pause_save.take() {
                started.send(()).unwrap();
                release
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .expect("Tokio must make progress during a blocked snapshot");
            }
        }
        match persist::save_floors(path, &floors) {
            Ok(()) => self.persist_failures = 0,
            Err(why) => {
                self.persist_failures += 1;
                tracing::error!(%why, path = %path.display(), consecutive = self.persist_failures, "could not persist the durable provider floor");
                if self.persist_failures >= PERSIST_FAILURES_TO_DISABLE {
                    tracing::error!(
                        "the durable floor is not being made durable; refusing to admit records until restart"
                    );
                    self.floor_available = false;
                }
            }
        }
    }
}

impl Default for FloorStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::peer_id_of_provider;
    use ed25519_dalek::SigningKey;
    use peer_fabric::{
        Blake3Digest, ProviderWithdrawal, TransportOffer, sign_provider_record,
        sign_provider_withdrawal,
    };

    fn signer(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }
    fn provider_of(sk: &SigningKey) -> NodeId {
        NodeId::from_bytes(sk.verifying_key().to_bytes())
    }
    fn peer_of(sk: &SigningKey) -> PeerId {
        peer_id_of_provider(&provider_of(sk)).expect("valid ed25519 identity")
    }
    /// A signed self-serve provide from `sk` under a DISTINCT content key per `nth`.
    fn signed_provide(sk: &SigningKey, nth: u64, sequence: u64, expiry: u64) -> ProviderAssertion {
        let provider = provider_of(sk);
        // Distinct key per index: a fresh (key, provider) slot each time.
        let key = ContentKey::derive_from_signed_nar_hash(&(nth).to_be_bytes_padded());
        let record = ProviderRecord {
            key,
            content: Blake3Digest::from_bytes([0xaa; 32]),
            provider,
            offers: vec![TransportOffer::libp2p(provider)],
            sequence,
            issued_at: 0,
            expiry,
            signature: [0u8; 64],
        };
        ProviderAssertion::Provide(sign_provider_record(sk, &record))
    }

    /// A signed self-serve withdrawal tombstone from `sk` under a DISTINCT content key per `nth`.
    fn signed_withdraw(sk: &SigningKey, nth: u64, sequence: u64, expiry: u64) -> ProviderAssertion {
        let provider = provider_of(sk);
        let key = ContentKey::derive_from_signed_nar_hash(&(nth).to_be_bytes_padded());
        let withdrawal = ProviderWithdrawal {
            key,
            provider,
            sequence,
            issued_at: 0,
            expiry,
            signature: [0u8; 64],
        };
        ProviderAssertion::Withdraw(sign_provider_withdrawal(sk, &withdrawal))
    }

    // Small helper: derive a 32-byte nar-hash from a counter.
    trait Padded {
        fn to_be_bytes_padded(self) -> [u8; 32];
    }
    impl Padded for u64 {
        fn to_be_bytes_padded(self) -> [u8; 32] {
            let mut out = [0u8; 32];
            out[24..].copy_from_slice(&self.to_be_bytes());
            out
        }
    }

    #[test]
    fn perf25_only_live_valid_positives_make_a_full_floor_incomplete() {
        let sk = signer(1);
        let peer = peer_of(&sk);
        let mut store = FloorStore::with_cap(1);
        assert!(
            store
                .admit(peer, signed_provide(&sk, 0, 1, 100), 0)
                .is_some()
        );
        let ignored = [
            (peer, signed_withdraw(&sk, 1, 1, 200)),
            (peer, signed_provide(&sk, 2, 1, 10)),
            (peer, signed_provide(&sk, 3, 1, u64::MAX)),
            (peer_of(&signer(2)), signed_provide(&sk, 4, 1, 200)),
        ];
        let batch = store.admit_batch(ignored, 10).unwrap();
        assert!(batch.records.is_empty());
        assert!(!batch.capacity_refused);
        assert_eq!(store.expiry_sweeps, 1);

        // A later lookup may reclaim the expired slot and admit one caller.
        let batch = store
            .admit_batch(
                (1..=4).map(|key| (peer, signed_provide(&sk, key, 1, 200))),
                100,
            )
            .unwrap();
        assert_eq!(batch.records.len(), 1);
        assert!(batch.capacity_refused);
        assert_eq!(store.expiry_sweeps, 2);
        assert_eq!(store.guard_until.len(), store.inner.slot_count());
    }

    #[test]
    fn resolving_many_distinct_keys_never_exceeds_the_cap() {
        // Bounded floor with cap 4 flooded with 100 distinct attacker-chosen keys. The
        // retained set must NEVER exceed the cap, and once filled with live guards, overflow
        // keys fail closed rather than evicting live floors.
        let mut store = FloorStore::with_cap(4);
        let sk = signer(3);
        let peer = peer_of(&sk);
        for nth in 0..100u64 {
            let admitted = store.admit(peer, signed_provide(&sk, nth, 1, 10_000), 0);
            if nth < 4 {
                assert!(
                    admitted.is_some(),
                    "slots up to cap are admitted (nth={nth})"
                );
            } else {
                assert!(
                    admitted.is_none(),
                    "new slot beyond cap must fail closed while all retained guards are live (nth={nth})"
                );
            }
            assert!(
                store.inner.slot_count() <= 4,
                "the bounded floor must never exceed its cap (at nth={nth}, count={})",
                store.inner.slot_count()
            );
        }
        assert_eq!(
            store.inner.slot_count(),
            4,
            "the floor holds exactly the cap at rest"
        );
    }

    #[test]
    fn capacity_flood_never_evicts_live_active_floor_or_tombstone() {
        // Fail-closed eviction guard bite: fill a cap-2 store with one live active floor
        // (seq 5) and one live withdrawal tombstone (seq 6), then flood 64 distinct keys.
        // Neither live guard may be evicted, so a subsequent rollback (seq 3) and tombstone
        // resurrection (seq 1) are STILL rejected; once the guards expire, sweep reclaims
        // space and new slots can enter again.
        let mut store = FloorStore::with_cap(2);
        let sk = signer(11);
        let peer = peer_of(&sk);

        assert!(
            store
                .admit(peer, signed_provide(&sk, 0, 5, 10_000), 0)
                .is_some(),
            "active floor seq 5 admitted"
        );
        assert!(
            store
                .admit(peer, signed_withdraw(&sk, 1, 6, 10_000), 0)
                .is_none(),
            "withdrawal tombstone seq 6 lands in slot 1"
        );
        assert_eq!(store.inner.slot_count(), 2);

        // Flood 64 distinct attacker keys while both guards are live.
        for nth in 2..66u64 {
            assert!(
                store
                    .admit(peer, signed_provide(&sk, nth, 1, 10_000), 0)
                    .is_none(),
                "overflow key {nth} must be refused at capacity"
            );
        }
        assert_eq!(store.inner.slot_count(), 2);

        // Neither live guard was evicted: rollback and resurrection are both still blocked.
        assert!(
            store
                .admit(peer, signed_provide(&sk, 0, 3, 10_000), 0)
                .is_none(),
            "active floor seq 5 survived the flood and still rejects seq 3 rollback"
        );
        assert!(
            store
                .admit(peer, signed_provide(&sk, 1, 1, 10_000), 0)
                .is_none(),
            "live tombstone seq 6 survived the flood and still blocks seq 1 resurrection"
        );
        // Existing live slots can still be refreshed in place even at capacity.
        assert!(
            store
                .admit(peer, signed_provide(&sk, 0, 6, 10_000), 0)
                .is_some(),
            "refreshing an existing slot at capacity succeeds"
        );

        // Once both guards expire, a new slot triggers TTL sweep and is admitted.
        assert!(
            store
                .admit(peer, signed_provide(&sk, 99, 1, 20_000), 10_000)
                .is_some(),
            "expired guards are reclaimed so new slots can enter"
        );
        assert_eq!(store.inner.slot_count(), 1);
    }

    #[test]
    fn shorter_refresh_ttl_cannot_be_swept_early_to_allow_rollback() {
        // Monotonic guard_until bite: seq 1 has expiry 10_000, seq 2 refreshes with a shorter
        // expiry 2_000. At now=3_000 (past seq 2's expiry, before seq 1's expiry), capacity
        // pressure triggers a sweep; the slot must NOT be swept early, so replaying seq 1
        // still fails instead of rolling back seq 2 -> seq 1.
        let mut store = FloorStore::with_cap(1);
        let sk = signer(12);
        let peer = peer_of(&sk);

        assert!(
            store
                .admit(peer, signed_provide(&sk, 0, 1, 10_000), 0)
                .is_some()
        );
        assert!(
            store
                .admit(peer, signed_provide(&sk, 0, 2, 2_000), 0)
                .is_some()
        );
        // At now=3_000, seq 2 has lapsed, but seq 1 is still unexpired until 10_000.
        assert!(
            store
                .admit(peer, signed_provide(&sk, 1, 1, 10_000), 3_000)
                .is_none(),
            "slot guard must stay active until max observed expiry (10_000)"
        );
        assert!(
            store
                .admit(peer, signed_provide(&sk, 0, 1, 10_000), 3_000)
                .is_none(),
            "replay of older longer-lived seq 1 must still be rejected at now=3_000"
        );
    }

    #[test]
    fn expired_slots_are_swept_before_live_floors_are_evicted() {
        // At the cap, a NEW admit first drops an EXPIRED slot (which guards nothing)
        // rather than a live floor. Seed the cap with soon-expiring slots, advance `now`
        // past them, then admit a fresh long-lived one: the sweep reclaims space so the
        // live newcomer lands and the count stays at the cap.
        let mut store = FloorStore::with_cap(2);
        let sk = signer(4);
        let peer = peer_of(&sk);
        store.admit(peer, signed_provide(&sk, 0, 1, 100), 0);
        store.admit(peer, signed_provide(&sk, 1, 1, 100), 0);
        assert_eq!(store.inner.slot_count(), 2);
        // now=200 is past both seeds' expiry; a fresh long-lived record admits.
        let admitted = store.admit(peer, signed_provide(&sk, 2, 1, 10_000), 200);
        assert!(admitted.is_some());
        assert!(store.inner.slot_count() <= 2);
    }

    #[test]
    fn a_refresh_of_an_existing_slot_does_not_grow_the_set() {
        let mut store = FloorStore::with_cap(8);
        let sk = signer(5);
        let peer = peer_of(&sk);
        store.admit(peer, signed_provide(&sk, 0, 1, 10_000), 0);
        store.admit(peer, signed_provide(&sk, 0, 2, 20_000), 0); // same key, newer seq
        assert_eq!(
            store.inner.slot_count(),
            1,
            "a refresh updates, never grows"
        );
    }

    #[test]
    fn security_sec07_a_running_consumer_reclaims_only_fully_expired_guards() {
        let sk = signer(6);
        let peer = peer_of(&sk);
        for withdrawn in [false, true] {
            let mut store = FloorStore::with_cap(4);
            assert!(
                store
                    .admit(peer, signed_provide(&sk, 0, 40, 600), 0)
                    .is_some()
            );
            let next = if withdrawn {
                signed_withdraw(&sk, 0, 41, 60)
            } else {
                signed_provide(&sk, 0, 41, 60)
            };
            assert_eq!(store.admit(peer, next, 1).is_none(), withdrawn);
            // Expiry of the newest assertion alone cannot release a guard.
            assert!(
                store
                    .admit(peer, signed_provide(&sk, 0, 40, 600), 599)
                    .is_none()
            );
            assert!(
                store
                    .admit(peer, signed_provide(&sk, 0, 40, 600), 600)
                    .is_none()
            );
            // The producer sweeps expired sequence counters on startup. A
            // still-running consumer must agree with one restarted at t=600.
            assert!(
                store
                    .admit(peer, signed_provide(&sk, 0, 1, 612), 600)
                    .is_some(),
                "a fresh provider record lost to a fully expired guard"
            );
            assert!(
                store
                    .admit(peer, signed_provide(&sk, 0, 40, 600), 601)
                    .is_none()
            );
        }
    }

    #[test]
    fn security_sec07_restart_preserves_longest_replay_guard() {
        let path = std::env::temp_dir().join(format!("floor-{}", PeerId::random()));
        let sk = signer(6);
        let peer = peer_of(&sk);
        let mut store = FloorStore::durable_at(path.clone(), 4, 0);
        let old = || signed_provide(&sk, 0, 1, 600);
        assert!(store.admit(peer, old(), 0).is_some());
        assert!(
            store
                .admit(peer, signed_provide(&sk, 0, 2, 60), 1)
                .is_some()
        );
        assert!(store.admit(peer, old(), 90).is_none());
        drop(store);
        let mut restarted = FloorStore::durable_at(path.clone(), 4, 90);
        let replayed = restarted.admit(peer, old(), 90).is_some();
        std::fs::remove_file(path).unwrap();
        assert!(!replayed, "restart resurrected superseded sequence 1");
    }

    #[test]
    fn a_durable_floor_survives_a_restart_and_still_rejects_a_rollback() {
        let path = std::env::temp_dir().join(format!(
            "nix-p2p-floor-restart-{}-{:?}.txt",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);

        let sk = signer(6);
        let peer = peer_of(&sk);
        let now = crate::unix_now();
        let expiry = now + 3_600;

        {
            let mut store = FloorStore::durable(path.clone(), 64);
            assert!(
                store
                    .admit(peer, signed_provide(&sk, 0, 5, expiry), now)
                    .is_some(),
                "seq 5 is admitted and its floor persisted"
            );
        } // dropped == restart

        let mut restarted = FloorStore::durable(path.clone(), 64);
        assert!(
            restarted
                .admit(peer, signed_provide(&sk, 0, 3, expiry), now)
                .is_none(),
            "a rollback below the persisted floor is rejected after a restart"
        );
        assert!(
            restarted
                .admit(peer, signed_provide(&sk, 0, 5, expiry), now)
                .is_some(),
            "the current record is still served after a restart"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn durable_reload_sweeps_expired_and_caps_oversized_floor_file() {
        // Reload sweep/cap bite: an oversized floor file containing expired entries and
        // more live entries than `cap` must sweep expired entries and cap live slots at
        // startup rather than bypassing `cap`.
        let path = std::env::temp_dir().join(format!(
            "nix-p2p-floor-reload-cap-{}-{:?}.txt",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);

        let sk = signer(13);
        let provider = provider_of(&sk);
        let now = 10_000u64;
        let mut floors = Vec::new();
        // 5 expired tombstones that must be swept on reload.
        for nth in 0..5u64 {
            let key = ContentKey::derive_from_signed_nar_hash(&nth.to_be_bytes_padded());
            floors.push((
                key,
                provider,
                SlotFloor::Withdrawn {
                    sequence: 10,
                    expiry: now - nth,
                },
            ));
        }
        // 10 live active records exceeding cap=4.
        for nth in 10..20u64 {
            let ProviderAssertion::Provide(record) = signed_provide(&sk, nth, nth, now + nth * 100)
            else {
                unreachable!()
            };
            floors.push((record.key, provider, SlotFloor::Active(record)));
        }
        persist::save_floors(&path, &floors).expect("seed oversized floor file");

        let reloaded = FloorStore::durable_at(path.clone(), 4, now);
        assert_eq!(
            reloaded.inner.slot_count(),
            4,
            "durable reload must enforce cap at startup"
        );
        for nth in 0..5u64 {
            let key = ContentKey::derive_from_signed_nar_hash(&nth.to_be_bytes_padded());
            assert!(
                !reloaded.inner.contains_slot(&key, &provider),
                "expired slot {nth} must be swept on reload"
            );
        }

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_durable_store_fails_closed_when_the_floor_file_cannot_be_read() {
        let dir = std::env::temp_dir().join(format!(
            "nix-p2p-floor-closed-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("floor.txt");
        std::fs::write(&path, [0xff, 0xfe, 0x00, 0x01]).expect("corrupt floor file");

        let sk = signer(7);
        let peer = peer_of(&sk);
        let mut store = FloorStore::durable(path.clone(), 64);
        assert!(
            store
                .admit(peer, signed_provide(&sk, 0, 5, 10_000), 0)
                .is_none(),
            "an unreadable durable floor must fail closed, not admit from an empty floor"
        );

        // First creation is NOT corruption: delete the file and the same path admits.
        std::fs::remove_file(&path).expect("remove corrupt file");
        let mut fresh = FloorStore::durable(path.clone(), 64);
        assert!(
            fresh
                .admit(peer, signed_provide(&sk, 0, 5, 10_000), 0)
                .is_some(),
            "an ABSENT floor file is first creation, not a failure"
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn a_durable_store_fails_closed_when_persists_repeatedly_fail() {
        let dir = std::env::temp_dir().join(format!(
            "nix-p2p-floor-persist-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).expect("sub dir");
        let path = sub.join("floor.txt");

        let sk = signer(8);
        let peer = peer_of(&sk);
        let mut store = FloorStore::durable(path.clone(), 64);
        assert!(
            store
                .admit(peer, signed_provide(&sk, 0, 1, 10_000), 0)
                .is_some(),
            "first admit persists fine"
        );

        // Break durability: the parent of the floor file becomes a regular file, so every
        // subsequent persist (write-temp + rename) fails.
        std::fs::remove_file(&path).expect("remove floor file");
        std::fs::remove_dir(&sub).expect("remove sub dir");
        std::fs::write(&sub, b"now a file").expect("block the dir");

        // Distinct keys each advance the floor, so each admit triggers a persist.
        assert!(
            store
                .admit(peer, signed_provide(&sk, 1, 1, 10_000), 0)
                .is_none(),
            "an unsaved batch must not be surfaced"
        );
        assert!(
            store
                .admit(peer, signed_provide(&sk, 2, 1, 10_000), 0)
                .is_none(),
            "the batch that disables durability must also be withheld"
        );
        assert!(
            store
                .admit(peer, signed_provide(&sk, 3, 1, 10_000), 0)
                .is_none(),
            "repeated persist failures must fail closed, not admit further records"
        );

        let _ = std::fs::remove_file(&sub);
        let _ = std::fs::remove_dir(&dir);
    }

    fn prop_runner() -> proptest::test_runner::TestRunner {
        use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};
        let cases = std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|raw| raw.parse::<u32>().ok())
            .unwrap_or(64);
        let config = Config {
            cases,
            failure_persistence: None,
            ..Config::default()
        };
        if std::env::var_os("PROPTEST_FREE_SEED").is_some() {
            TestRunner::new(config)
        } else {
            TestRunner::new_with_rng(config, TestRng::deterministic_rng(RngAlgorithm::ChaCha))
        }
    }

    #[derive(Debug, Clone)]
    enum FloorOp {
        Active {
            seq: u64,
            payload_tag: u8,
            expiry_delta: u64,
        },
        Tombstone {
            seq: u64,
            expiry_delta: u64,
        },
        Replay {
            history_idx: usize,
        },
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum ModelSlot {
        Active {
            seq: u64,
            payload_tag: u8,
            expiry: u64,
        },
        Tombstone {
            seq: u64,
            expiry: u64,
        },
    }

    impl ModelSlot {
        fn seq(&self) -> u64 {
            match self {
                ModelSlot::Active { seq, .. } | ModelSlot::Tombstone { seq, .. } => *seq,
            }
        }
    }

    #[test]
    fn prop_floor_store_anti_rollback_and_tombstone_dominance() {
        use proptest::prelude::*;

        let op_strategy = prop_oneof![
            3 => (1u64..=24, any::<u8>(), 10u64..=10_000).prop_map(|(seq, payload_tag, expiry_delta)| {
                FloorOp::Active { seq, payload_tag, expiry_delta }
            }),
            2 => (1u64..=24, 10u64..=10_000).prop_map(|(seq, expiry_delta)| {
                FloorOp::Tombstone { seq, expiry_delta }
            }),
            3 => (0usize..=64).prop_map(|history_idx| FloorOp::Replay { history_idx }),
        ];

        let strategy = (1u8..=250, prop::collection::vec(op_strategy, 1..=48));
        prop_runner()
            .run(&strategy, |(seed, ops)| {
                let sk = signer(seed);
                let provider = provider_of(&sk);
                let peer = peer_of(&sk);
                let key = ContentKey::derive_from_signed_nar_hash(&[seed; 32]);
                let now = 1_000u64;

                let make_active = |seq: u64, payload_tag: u8, expiry: u64| {
                    let record = ProviderRecord {
                        key,
                        content: Blake3Digest::from_bytes([payload_tag; 32]),
                        provider,
                        offers: vec![TransportOffer::libp2p(provider)],
                        sequence: seq,
                        issued_at: 0,
                        expiry,
                        signature: [0u8; 64],
                    };
                    ProviderAssertion::Provide(sign_provider_record(&sk, &record))
                };
                let make_tombstone = |seq: u64, expiry: u64| {
                    let withdrawal = ProviderWithdrawal {
                        key,
                        provider,
                        sequence: seq,
                        issued_at: 0,
                        expiry,
                        signature: [0u8; 64],
                    };
                    ProviderAssertion::Withdraw(sign_provider_withdrawal(&sk, &withdrawal))
                };

                let mut store = FloorStore::with_cap(16);
                let mut model: Option<ModelSlot> = None;
                let mut highest_seq: u64 = 0;
                let mut history: Vec<(ProviderAssertion, Option<u8>)> = Vec::new();

                for op in ops {
                    let (assertion, payload_tag_opt) = match op {
                        FloorOp::Active {
                            seq,
                            payload_tag,
                            expiry_delta,
                        } => {
                            let a = make_active(seq, payload_tag, now + expiry_delta);
                            history.push((a.clone(), Some(payload_tag)));
                            (a, Some(payload_tag))
                        }
                        FloorOp::Tombstone { seq, expiry_delta } => {
                            let a = make_tombstone(seq, now + expiry_delta);
                            history.push((a.clone(), None));
                            (a, None)
                        }
                        FloorOp::Replay { history_idx } => {
                            if history.is_empty() {
                                continue;
                            }
                            history[history_idx % history.len()].clone()
                        }
                    };

                    let offered_seq = assertion.sequence();
                    let offered_expiry = assertion.expiry();
                    let prev_highest = highest_seq;
                    let admitted = store.admit(peer, assertion.clone(), now);

                    match (&model, &assertion) {
                        (None, ProviderAssertion::Provide(_)) => {
                            let tag = payload_tag_opt.unwrap();
                            prop_assert!(admitted.is_some());
                            prop_assert_eq!(admitted.as_ref().unwrap().sequence, offered_seq);
                            model = Some(ModelSlot::Active {
                                seq: offered_seq,
                                payload_tag: tag,
                                expiry: offered_expiry,
                            });
                            highest_seq = offered_seq;
                        }
                        (None, ProviderAssertion::Withdraw(_)) => {
                            prop_assert!(admitted.is_none());
                            model = Some(ModelSlot::Tombstone {
                                seq: offered_seq,
                                expiry: offered_expiry,
                            });
                            highest_seq = offered_seq;
                        }
                        (Some(cur), ProviderAssertion::Provide(_)) => {
                            let cur_seq = cur.seq();
                            let tag = payload_tag_opt.unwrap();
                            if offered_seq > cur_seq {
                                prop_assert!(admitted.is_some());
                                prop_assert_eq!(admitted.as_ref().unwrap().sequence, offered_seq);
                                prop_assert_eq!(
                                    admitted.as_ref().unwrap().content,
                                    Blake3Digest::from_bytes([tag; 32])
                                );
                                model = Some(ModelSlot::Active {
                                    seq: offered_seq,
                                    payload_tag: tag,
                                    expiry: offered_expiry,
                                });
                                highest_seq = offered_seq;
                            } else if let ModelSlot::Active {
                                seq,
                                payload_tag,
                                expiry,
                            } = *cur
                                && offered_seq == seq
                                && tag == payload_tag
                                && offered_expiry == expiry
                            {
                                // Idempotent refresh of the exact current active record.
                                prop_assert!(admitted.is_some());
                                prop_assert_eq!(admitted.as_ref().unwrap().sequence, seq);
                            } else {
                                // Lower sequence, same-sequence conflict, or ANY provide at
                                // <= tombstone sequence MUST be rejected (no rollback / no
                                // tombstone resurrection).
                                prop_assert!(
                                    admitted.is_none(),
                                    "resurrected or rolled back: model={cur:?}, offered_seq={offered_seq}"
                                );
                            }
                        }
                        (Some(cur), ProviderAssertion::Withdraw(_)) => {
                            // A withdrawal is never surfaced as a live provider record.
                            prop_assert!(admitted.is_none());
                            if offered_seq > cur.seq() {
                                model = Some(ModelSlot::Tombstone {
                                    seq: offered_seq,
                                    expiry: offered_expiry,
                                });
                                highest_seq = offered_seq;
                            }
                        }
                    }

                    // Floor sequence is strictly monotone non-decreasing.
                    prop_assert!(highest_seq >= prev_highest);
                    prop_assert_eq!(store.inner.slot_count(), usize::from(model.is_some()));

                    // Directory lookup matches the reference model exactly: a tombstoned
                    // slot NEVER surfaces a provider; an active slot surfaces only the
                    // current highest sequence and payload.
                    let live = store.inner.find_providers(&key, now);
                    match &model {
                        None | Some(ModelSlot::Tombstone { .. }) => {
                            prop_assert!(live.is_empty());
                        }
                        Some(ModelSlot::Active {
                            seq, payload_tag, ..
                        }) => {
                            prop_assert_eq!(live.len(), 1);
                            prop_assert_eq!(live[0].sequence, *seq);
                            prop_assert_eq!(
                                live[0].content,
                                Blake3Digest::from_bytes([*payload_tag; 32])
                            );
                        }
                    }
                }

                // Exhaustive post-run replay check: replaying ANY superseded or
                // tombstoned Active assertion from history MUST NEVER resurrect it.
                for (hist_assertion, hist_tag) in &history {
                    if let ProviderAssertion::Provide(_) = hist_assertion {
                        let is_current_exact = matches!(
                            &model,
                            Some(ModelSlot::Active {
                                seq,
                                payload_tag,
                                expiry,
                            }) if hist_assertion.sequence() == *seq
                                && *hist_tag == Some(*payload_tag)
                                && hist_assertion.expiry() == *expiry
                        );
                        if !is_current_exact {
                            prop_assert!(
                                store.admit(peer, hist_assertion.clone(), now).is_none(),
                                "superseded/tombstoned historical assertion at seq {} was resurrected",
                                hist_assertion.sequence()
                            );
                        }
                    }
                }
                Ok(())
            })
            .unwrap();
    }
}
