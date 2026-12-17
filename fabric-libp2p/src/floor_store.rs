//! [`FloorStore`] - the BOUNDED anti-rollback floor the directory keeps across queries
//! (TASK-176 #3). It wraps the frozen [`peer_fabric::ProviderRecordSet`] (the validation
//! oracle) with a hard entry CAP + LRU/TTL eviction, closing the memory/DoS vector
//! TASK-152 documented as an honest limit: the set never evicted, and `provider` is
//! attacker-choosable (anyone may announce under any key), so resolving attacker-chosen
//! keys grew it without bound.
//!
//! The frozen module explicitly HANDS GC to the backend ("a real DHT GCs it by TTL; that
//! is the backend's job"), so the bound lives HERE, over the store's GC primitives
//! ([`ProviderRecordSet::evict_expired`] / [`ProviderRecordSet::remove_slot`] /
//! [`ProviderRecordSet::slot_count`]), not inside the frozen oracle.
//!
//! ## The bound, and what it costs
//!
//! `slot_count()` is capped at [`DEFAULT_STORE_CAP`]. A NEW slot that would exceed the
//! cap first triggers a TTL sweep, then, if still over, evicts the LEAST-recently-touched
//! live slot. Evicting ANY live floor DEGRADES that one `(key, provider)` to session-fresh:
//! a subsequent replay below the forgotten floor is admitted again, a ROLLBACK if the
//! evicted floor was Active and a RESURRECTION of the withdrawn provider if it was a live
//! TOMBSTONE. The TTL sweep is NOT a clean "guards nothing" reclaim either: because
//! sequence and expiry are independent signed fields, an expired active/tombstone slot
//! dropped by the sweep can be rolled back / resurrected by a replay of an older record
//! carrying a longer still-valid expiry (see `ProviderRecordSet::evict_expired`). This
//! residue is BOUNDED (the same window a restart has) and is the price of a hard memory
//! bound against an attacker who controls keys, providers, sequences AND TTLs; a pure TTL
//! sweep cannot bound memory within the TTL window, so the hard cap + LRU is load-bearing.
//! A FAIL-CLOSED bound that never drops a live floor/tombstone (a guard window) is TASK-188;
//! this store makes the DoS/memory guarantee (#3), not a fail-closed anti-rollback one.

use std::collections::VecDeque;
use std::path::PathBuf;

use libp2p::PeerId;
use peer_fabric::{ContentKey, NodeId, ProviderAssertion, ProviderRecord, ProviderRecordSet};

use crate::directory::{Admitted, admit};
use crate::persist;

/// The hard cap on `(key, provider)` slots the consumer floor retains. A slot is a few
/// fixed fields plus <= 4 small offers (worst case ~324 bytes in the frozen record), so
/// 4096 slots is a few MB of headroom - generous for honest use, and a firm ceiling an
/// attacker flooding distinct keys cannot breach. It is a BACKEND policy number (not a
/// frozen wire rule), tunable here without touching the oracle.
pub const DEFAULT_STORE_CAP: usize = 4096;

/// The bounded anti-rollback floor. Wraps the frozen [`ProviderRecordSet`] and an LRU
/// order over its live slots, with OPTIONAL on-disk durability (TASK-176 #1): when a
/// `path` is configured, the floor is loaded at construction and re-flushed whenever it
/// advances, so a restarted consumer still rejects a rolled-back record.
pub struct FloorStore {
    inner: ProviderRecordSet,
    /// LRU order of the live slots, LEAST-recently-touched at the front (the eviction
    /// end). Kept in sync with `inner`: every touch moves a slot to the back, every
    /// eviction pops the front, and a TTL sweep reconciles what it dropped.
    order: VecDeque<(ContentKey, NodeId)>,
    cap: usize,
    /// The durable-floor file, or `None` for an in-memory (session-scoped) floor.
    path: Option<PathBuf>,
    /// Whether the durable floor can be established at all. `false` ONLY ever in DURABLE
    /// mode, when the required floor was unreadable at construction or a persist now
    /// repeatedly fails; while `false` no record is surfaced (fail-closed - see [`Self::admit`]).
    /// An in-memory floor is always available: session-fresh is its contract.
    floor_available: bool,
    /// Consecutive failed floor persists. A single transient write failure is tolerated
    /// (the in-memory floor still guards this session); [`PERSIST_FAILURES_TO_DISABLE`]
    /// in a row fail-close the store.
    persist_failures: u32,
}

/// How many CONSECUTIVE floor-persist failures disable admission in durable mode. The
/// first failure is treated as transient (the in-memory floor still holds this session,
/// so the anti-rollback guarantee survives until restart); a second one right after means
/// the floor is not being made durable and the durable claim must stop silently
/// continuing.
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
            order: VecDeque::new(),
            cap: cap.max(1),
            path: None,
            floor_available: true,
            persist_failures: 0,
        }
    }

    /// A bounded floor DURABLY backed by `path`: any existing floor is loaded (so a
    /// restart re-seeds its anti-rollback state), and every advance is re-flushed. An
    /// ABSENT file is first creation (an empty floor); a file that EXISTS but cannot be
    /// read fails CLOSED - the whole floor is unknown, so the store refuses to admit any
    /// record for the rest of the session rather than silently restarting from an empty
    /// floor and accepting an older still-valid record (restart = the recovery path).
    pub fn durable(path: PathBuf, cap: usize) -> Self {
        let mut store = FloorStore {
            inner: ProviderRecordSet::new(),
            order: VecDeque::new(),
            cap: cap.max(1),
            path: Some(path.clone()),
            floor_available: true,
            persist_failures: 0,
        };
        match persist::load_floors(&path) {
            Ok(floors) => {
                for (key, provider, floor) in floors {
                    store.inner.restore_floor(key, provider, floor);
                    store.order.push_back((key, provider));
                }
            }
            Err(why) => {
                tracing::error!(%why, path = %path.display(), "could not read the durable provider floor; refusing to admit records until restart");
                store.floor_available = false;
            }
        }
        store
    }

    /// Apply one fetched, decoded `assertion` (from DHT provider `peer`) against the
    /// bounded floor, returning the live record IFF it is admitted (see [`admit`] for the
    /// per-assertion decision). Enforces the entry cap around the admit so the retained
    /// set never exceeds `cap`, and re-flushes the durable floor when it advanced.
    pub fn admit(
        &mut self,
        peer: PeerId,
        assertion: ProviderAssertion,
        now: u64,
    ) -> Option<ProviderRecord> {
        // FAIL-CLOSED (durable mode only): while the required floor cannot be established
        // (unreadable at restart, or a persist now repeatedly failing), the anti-rollback
        // guarantee for every slot is unavailable, so no record is surfaced - resolving to
        // this provider is disabled rather than serving from a floor that was silently
        // empty when it should not have been. An in-memory floor is never marked
        // unavailable; session-fresh is its contract.
        if !self.floor_available {
            return None;
        }
        let key = *assertion.key();
        let provider = *assertion.provider();

        let Admitted {
            record,
            floor_advanced,
        } = admit(&mut self.inner, peer, assertion, now);

        // Track LRU position for whatever slot now exists at (key, provider): a fresh
        // apply created it, a refresh updated it, a spoof left a pre-existing one intact.
        // Moving it to the back (MRU) keeps a just-touched slot safe from the eviction
        // that follows.
        if self.inner.contains_slot(&key, &provider) {
            self.touch(key, provider);
        }
        let evicted = self.enforce_cap(now);
        // Persist only when the durable state actually changed: an advanced floor, or an
        // eviction that dropped a persisted slot. Idempotent refreshes and rejected
        // replays (the steady-state majority) leave the file untouched, so a busy
        // consumer is not writing on every resolve.
        if self.path.is_some() && (floor_advanced || evicted) {
            self.persist();
        }
        record
    }

    /// Move `(key, provider)` to the MRU end of the LRU order (removing any stale copy).
    /// O(n) in the retained set, which the cap keeps small, and only on a touched slot.
    fn touch(&mut self, key: ContentKey, provider: NodeId) {
        self.order.retain(|slot| *slot != (key, provider));
        self.order.push_back((key, provider));
    }

    /// Bring `slot_count` back to `<= cap`: sweep expired slots first (they guard
    /// nothing), then LRU-evict live floors from the front until under the cap. Returns
    /// whether anything was removed (so the caller knows a durable re-flush is due).
    fn enforce_cap(&mut self, now: u64) -> bool {
        if self.inner.slot_count() <= self.cap {
            return false;
        }
        let mut removed = self.inner.evict_expired(now) > 0;
        if removed {
            self.order.retain(|(k, p)| self.inner.contains_slot(k, p));
        }
        while self.inner.slot_count() > self.cap {
            match self.order.pop_front() {
                Some((k, p)) => {
                    self.inner.remove_slot(&k, &p);
                    removed = true;
                }
                // Order desynced (should not happen): nothing left to evict by LRU, so
                // stop rather than spin. The cap is still honored on the next admit.
                None => break,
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
        match persist::save_floors(path, &self.inner.export_floors()) {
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
    fn resolving_many_distinct_keys_never_exceeds_the_cap() {
        // THE #3 DoS BITE: a bounded floor with cap 4, flooded with 100 distinct
        // attacker-chosen keys (same provider - one signer). The retained set must NEVER
        // exceed the cap. Remove the enforce_cap eviction and slot_count climbs to 100 -
        // the assertion fails on the first admit past the cap.
        let mut store = FloorStore::with_cap(4);
        let sk = signer(3);
        let peer = peer_of(&sk);
        for nth in 0..100u64 {
            let admitted = store.admit(peer, signed_provide(&sk, nth, 1, 1_000_000), 0);
            assert!(admitted.is_some(), "each fresh honest record is admitted");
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
    fn a_durable_floor_survives_a_restart_and_still_rejects_a_rollback() {
        // THE #1 RESTART BITE: a durable store admits seq 5 (its floor advances and is
        // flushed to disk), is DROPPED (a process restart), then a fresh durable store on
        // the SAME path re-seeds the floor from disk - so a rolled-back seq-3 record is
        // still rejected. Mutation A: skip the persist() flush -> the file is empty ->
        // the restart re-seeds nothing -> seq 3 is admitted. Mutation B: skip the
        // load_floors re-seed in `durable` -> same. Either way the assertion fails.
        let path = std::env::temp_dir().join(format!(
            "nix-p2p-floor-restart-{}-{:?}.txt",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);

        let sk = signer(6);
        let peer = peer_of(&sk);

        {
            let mut store = FloorStore::durable(path.clone(), 64);
            assert!(
                store
                    .admit(peer, signed_provide(&sk, 0, 5, 1_000_000), 0)
                    .is_some(),
                "seq 5 is admitted and its floor persisted"
            );
        } // dropped == restart

        let mut restarted = FloorStore::durable(path.clone(), 64);
        // THE ROLLBACK IS TESTED FIRST, with NO re-observation this session: a seq-3
        // record is rejected PURELY by the floor re-seeded from disk. (Re-observing seq 5
        // first would rebuild the floor in-memory and mask a missing persist - the trap
        // this ordering avoids.)
        assert!(
            restarted
                .admit(peer, signed_provide(&sk, 0, 3, 1_000_000), 0)
                .is_none(),
            "a rollback below the persisted floor is rejected after a restart"
        );
        // And the current record still serves (idempotent against the restored floor).
        assert!(
            restarted
                .admit(peer, signed_provide(&sk, 0, 5, 1_000_000), 0)
                .is_some(),
            "the current record is still served after a restart"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_durable_store_fails_closed_when_the_floor_file_cannot_be_read() {
        // FAIL-CLOSED BITE: a floor file that EXISTS but cannot be read (here: non-UTF-8
        // bytes, i.e. a corrupt file; a permissions/EIO failure behaves the same) must NOT
        // be silently treated as an empty floor - that would restart the consumer from a
        // floor it never established and let an older still-valid record back in. The
        // store refuses to admit anything until restart. OLD CODE (load error -> Vec::new())
        // admits the fresh record, so the first assertion fails on it. First creation
        // (file ABSENT) stays admitted - the last assertions pin that distinction.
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
                .admit(peer, signed_provide(&sk, 0, 5, 1_000_000), 0)
                .is_none(),
            "an unreadable durable floor must fail closed, not admit from an empty floor"
        );

        // First creation is NOT corruption: delete the file and the same path admits.
        std::fs::remove_file(&path).expect("remove corrupt file");
        let mut fresh = FloorStore::durable(path.clone(), 64);
        assert!(
            fresh
                .admit(peer, signed_provide(&sk, 0, 5, 1_000_000), 0)
                .is_some(),
            "an ABSENT floor file is first creation, not a failure"
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn a_durable_store_fails_closed_when_persists_repeatedly_fail() {
        // FAIL-CLOSED BITE, the WRITE side: the floor advances but CANNOT be made durable
        // (here: the floor file's parent stops being a directory). A single transient
        // failure is tolerated; once failures repeat the store must stop admitting (its
        // durable claim is hollow) instead of logging-and-continuing. OLD CODE (errors
        // logged only) admits every record, so the final assertion fails on it.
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
                .admit(peer, signed_provide(&sk, 0, 1, 1_000_000), 0)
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
                .admit(peer, signed_provide(&sk, 1, 1, 1_000_000), 0)
                .is_some(),
            "a single transient persist failure is tolerated"
        );
        assert!(
            store
                .admit(peer, signed_provide(&sk, 2, 1, 1_000_000), 0)
                .is_some(),
            "the record is surfaced; the failure that trips the limit is itself logged"
        );
        assert!(
            store
                .admit(peer, signed_provide(&sk, 3, 1, 1_000_000), 0)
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
