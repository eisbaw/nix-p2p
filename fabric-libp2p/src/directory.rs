//! [`Libp2pProviderDirectory`] - the kad-backed exact-key content directory (the
//! cornerstone). `find_providers` resolves a [`ContentKey`] to the signed
//! [`ProviderRecord`]s of every provider, purely through the DHT, and distinguishes a
//! healthy `Miss` from a could-not-consult `Unavailable`.

use std::sync::Arc;
use tokio::sync::Mutex;

use async_trait::async_trait;
use libp2p::PeerId;
use peer_fabric::{
    ApplyOutcome, ContentKey, DirectoryCapabilities, Disclosed, DiscoveryBudget, Exposure,
    ExposureLedger, ExposureSurface, Lookup, ProviderAssertion, ProviderDirectory, ProviderRecord,
    ProviderRecordSet, Recipient, RecordDecodeError, Unavailable, decode_provider_assertion,
};

use crate::floor_store::FloorStore;
use crate::keys::{peer_id_of_provider, provider_index_key, provider_value_key};
use crate::swarm::{ProviderFanOut, QueryFail, QueryReach, SwarmHandle, absence_from_reach};

/// The kad-backed [`ProviderDirectory`]. See the crate ADR for the HYBRID mapping.
pub struct Libp2pProviderDirectory {
    handle: SwarmHandle,
    ledger: Arc<ExposureLedger>,
    /// The per-`(ContentKey, provider)` monotonic floor (TASK-152, AC#3), wired from the
    /// frozen `peer_fabric::record_store` oracle. EVERY fetched, decoded, provider-bound
    /// assertion is `apply`-ed here before it can be returned, so a replayed-old /
    /// rolled-back / stale / withdrawn record that passes the codec but LOSES to a floor
    /// this node HOLDS is never surfaced as a live provider - catching a value the DHT
    /// rolled back between two lookups by the sequence this node already saw.
    ///
    /// HONEST LIMITS (do not over-read this as global, permanent, or production-durable
    /// anti-rollback):
    ///   * Expired slots can be reclaimed after every observed lifetime ends.
    ///     At capacity the store refuses new slots while all guards remain live.
    ///   * SESSION-SCOPED, not global. The guarantee is "no rollback BELOW a sequence THIS
    ///     node still holds", not "no rollback the network ever saw": a fresh consumer that
    ///     never saw the newer record cannot detect a rollback to an older-but-valid one.
    ///   * CROSS-RESTART DURABILITY IS PRODUCTION-WIRED (TASK-185), gated on a state dir.
    ///     [`FloorStore`] persists the floor on disk ([`FloorStore::durable`], TASK-176 #1),
    ///     and the `daemon-libp2p` production binary routes to
    ///     [`crate::Libp2pFabric::start_durable`] whenever `--libp2p-state-dir` is configured,
    ///     so the shipped consumer RELOADS its floor on restart through the production code
    ///     path (`start_durable`, not a test-only constructor). A node started WITHOUT a state
    ///     dir keeps the session-fresh (empty-on-restart) behaviour by choice. HONEST COVERAGE
    ///     NOTE: the TASK-185 restart integration test exercises the PROVIDER announce-sequence
    ///     across a restart end to end; the CONSUMER floor RELOAD across a restart is proven by
    ///     the `FloorStore::durable` unit test (`a_durable_floor_survives_a_restart_...`), not
    ///     yet by a consumer-restart arm through `run()`.
    ///
    /// Acquire asynchronously before dispatching one batch to a blocking worker.
    store: Arc<Mutex<FloorStore>>,
    state_lock: Option<Arc<crate::persist::StateDirLock>>,
}

/// The outcome of [`admit`]: the live record IFF admitted, plus whether the durable
/// floor ADVANCED (a strictly-newer positive record or a withdrawal tombstone), which is
/// the signal a persistent backend uses to decide it must re-flush its on-disk floor. An
/// idempotent refresh or a rejected replay leaves the floor unchanged, so it does not.
pub(crate) struct Admitted {
    /// The live record to return for this slot, or `None` (spoof / tombstone / lost to
    /// the floor / expired).
    pub record: Option<ProviderRecord>,
    /// Whether this admit MOVED the monotonic floor forward (persist-worthy).
    pub floor_advanced: bool,
}

pub(crate) fn valid_source_and_ttl(peer: PeerId, assertion: &ProviderAssertion, now: u64) -> bool {
    // Bind the signed record's provider to the index entry it was fetched under:
    // reject a peer that re-stored a third party's record at its own composite key.
    // Checked before apply so a spoof never reaches the durable floor.
    if peer_id_of_provider(assertion.provider()) != Some(peer) {
        tracing::warn!(
            %peer, provider = %assertion.provider(),
            "record provider does not derive to the index PeerId; \
             rejecting (possible index spoof)"
        );
        return false;
    }
    // Consumer-side TTL cap: reject any assertion (positive record or withdrawal tombstone)
    // whose remaining TTL exceeds MAX_RECORD_TTL_SECS. Expiry is inside the signed preimage,
    // so clamping would invalidate the signature and break durable reload; rejecting ensures
    // a malicious provider cannot mint a >24h record that outlives honest tombstones or an
    // immortal tombstone that permanently pins a bounded floor slot.
    let expiry = assertion.expiry();
    if expiry > now.saturating_add(crate::announcer::MAX_RECORD_TTL_SECS) {
        tracing::warn!(
            %peer,
            expiry,
            now,
            cap_secs = crate::announcer::MAX_RECORD_TTL_SECS,
            "rejecting provider assertion whose TTL exceeds the consumer cap"
        );
        return false;
    }
    true
}

/// Apply one fetched, decoded `assertion` (from the DHT provider `peer`) against the
/// durable floor and the PeerId<->provider binding, returning the live record IFF it is
/// admitted (see [`Admitted`]). `record` is `None` when the assertion is a
/// foreign-provider spoof (AC#4), a withdrawal tombstone, or LOSES to the monotonic floor
/// (replay / rollback / stale / already-expired, AC#3). PURE over `store`, so the whole
/// lifecycle decision is unit-testable without a live DHT.
pub(crate) fn admit(
    store: &mut ProviderRecordSet,
    peer: PeerId,
    assertion: ProviderAssertion,
    now: u64,
) -> Admitted {
    if !valid_source_and_ttl(peer, &assertion, now) {
        return Admitted {
            record: None,
            floor_advanced: false,
        };
    }
    match store.apply(&assertion, now) {
        // A positive record that is new/strictly-newer (Applied) or the byte-identical
        // current one re-fetched (Idempotent) is the live record for the slot. Only
        // Applied ADVANCES the floor; Idempotent leaves it byte-identical.
        outcome @ (ApplyOutcome::Applied | ApplyOutcome::Idempotent) => Admitted {
            record: match assertion {
                ProviderAssertion::Provide(record) => Some(record),
                // A withdrawal never becomes a positive record; an Idempotent re-broadcast
                // of the current tombstone stays withdrawn.
                ProviderAssertion::Withdraw(_) => None,
            },
            floor_advanced: outcome == ApplyOutcome::Applied,
        },
        ApplyOutcome::Withdrawn => {
            tracing::debug!(%peer, "provider withdrawal tombstoned the slot; not returning");
            Admitted {
                record: None,
                floor_advanced: true,
            }
        }
        ApplyOutcome::RejectedStale { current, offered } => {
            tracing::debug!(
                %peer, current, offered,
                "provider record lost to the monotonic floor \
                 (replay / rollback / stale); skipping"
            );
            Admitted {
                record: None,
                floor_advanced: false,
            }
        }
        ApplyOutcome::RejectedExpired { expiry, now } => {
            tracing::debug!(%peer, expiry, now, "provider record already expired; skipping");
            Admitted {
                record: None,
                floor_advanced: false,
            }
        }
    }
}

/// The RETRYABLE outcome for a lookup whose fan-out was TRUNCATED by the consumer `max_peers`
/// bound and yielded no live record (TASK-154 B2). This is NOT an authoritative absence: the
/// index named MORE providers than `max_peers`, we chased only the retained subset, and a
/// DISCARDED provider may have held the valid record. Returning `Miss` here would cross the
/// project TCB boundary ("a hostile/broken peer costs a retry, never a wrong answer") and would
/// poison negative caching - so a truncated-and-empty result is `Unavailable` (retryable with a
/// larger budget), never `Miss`. Carried as `Backend` (a catch-all the caller already treats as
/// non-absence) with a message that names the budget as the cause.
fn truncated_unavailable() -> Unavailable {
    Unavailable::Backend(
        "provider index named more providers than the max_peers fan-out budget; the consulted \
         subset held no live record but a discarded provider may be valid - retry with a larger \
         budget (not an authoritative absence)"
            .to_string(),
    )
}

/// Classify a GENUINELY empty provider index (the walk named nobody WE retained), a PURE
/// decision (TASK-154 B2). If nothing was discarded, defer to the near-key [`QueryReach`]
/// (Miss vs `InsufficientRouting`, TASK-174). But if the `max_peers` bound discarded EVERY
/// named provider (the degenerate `max_peers == 0` over a non-empty index), the empty fan-out
/// is NOT an authoritative absence - return the retryable outcome, never `Miss`.
fn classify_empty_index<T>(reach: QueryReach, truncated: bool) -> Lookup<T> {
    if truncated {
        Lookup::Unavailable(truncated_unavailable())
    } else {
        absence_from_reach(reach)
    }
}

/// Classify the outcome of the value-store phase (a PURE decision, unit-tested to bite
/// the Miss/Unavailable boundary the seam is built on).
///
///   * any positive record -> `Found`;
///   * no positive record but a value fetch could NOT be consulted -> `Unavailable`,
///     NEVER `Miss` (the index named providers; we simply could not fetch their
///     records - a caller must not cache this as authoritative absence);
///   * no positive record, none discarded, and every skip was HEALTHY (withdrawn / expired /
///     genuinely absent) -> `Miss`;
///   * no positive record but the fan-out was TRUNCATED by `max_peers` -> `Unavailable`
///     (TASK-154 B2): a discarded provider may have been valid, so a `Miss` would be a lie.
fn classify(
    records: Vec<ProviderRecord>,
    consult_failed: bool,
    truncated: bool,
) -> Lookup<Vec<ProviderRecord>> {
    if !records.is_empty() {
        Lookup::Found(records)
    } else if consult_failed {
        Lookup::Unavailable(Unavailable::Backend(
            "provider index named providers but their value records could not be consulted"
                .to_string(),
        ))
    } else if truncated {
        Lookup::Unavailable(truncated_unavailable())
    } else {
        Lookup::Miss
    }
}

impl Libp2pProviderDirectory {
    /// A directory driving `handle`, recording disclosures to `ledger`, with an
    /// IN-MEMORY (session-scoped) anti-rollback floor.
    pub fn new(handle: SwarmHandle, ledger: Arc<ExposureLedger>) -> Self {
        Self::with_floor(handle, ledger, FloorStore::new())
    }

    /// A directory whose anti-rollback floor is DURABLY backed by `floor_path`
    /// (TASK-176 #1): the floor is re-seeded from disk at startup and re-flushed as it
    /// advances, so a restarted consumer still rejects a rolled-back record.
    pub fn durable(
        handle: SwarmHandle,
        ledger: Arc<ExposureLedger>,
        floor_path: std::path::PathBuf,
    ) -> Self {
        Self::with_floor(
            handle,
            ledger,
            FloorStore::durable(floor_path, crate::floor_store::DEFAULT_STORE_CAP),
        )
    }

    fn with_floor(handle: SwarmHandle, ledger: Arc<ExposureLedger>, store: FloorStore) -> Self {
        Libp2pProviderDirectory {
            handle,
            ledger,
            store: Arc::new(Mutex::new(store)),
            state_lock: None,
        }
    }

    pub(crate) fn with_state_lock(
        mut self,
        lock: Option<Arc<crate::persist::StateDirLock>>,
    ) -> Self {
        self.state_lock = lock;
        self
    }

    /// The two-phase resolve, WITHOUT the outer deadline (the trait method wraps this
    /// in the budget timeout). Returns the same [`Lookup`] arms.
    ///
    /// AC#3 - BootstrapOutage vs Partition (TASK-153): the [`Unavailable`] enum carries
    /// both a [`Unavailable::BootstrapOutage`] ("never entered the network") and a
    /// [`Unavailable::Partition`] ("was on the network, now cut off from the answering
    /// keyspace") reason, and the AC asks to distinguish them WHERE DETECTABLE. At THIS
    /// layer they are NOT cleanly detectable, and we deliberately do not fake the
    /// distinction:
    ///   * An empty routing table (below) is ambiguous between "bootstrap never admitted
    ///     us" (BootstrapOutage) and "we were admitted and every peer has since aged out"
    ///     (a total Partition). kad exposes only the k-bucket count, not WHY it is empty,
    ///     so we map the whole empty-routing case to `InsufficientRouting` - the honest
    ///     "not authoritative for this key" reason, and the one the cornerstone test
    ///     pins. (Where the JOIN itself fails, `SwarmHandle::join_bootstraps` returns a
    ///     join error at the connectivity layer - a stringly-typed "every bootstrap dial
    ///     failed" today, not the typed `BootstrapOutage`; that connectivity boundary is
    ///     where a bootstrap-outage signal belongs, not here on the read path. Promoting
    ///     it to the typed `Unavailable::BootstrapOutage` is a connectivity-layer
    ///     follow-up, not a read-path detection.)
    ///   * A query `Timeout` over a POPULATED table (mapped to `DeadlineExceeded` below)
    ///     is indistinguishable, at this layer, between a genuine partition, transient
    ///     congestion, and a too-tight budget. Emitting `Partition` there would MISLABEL
    ///     a slow-but-healthy network, so we do not. A real partition detector would need
    ///     reachability/connection-liveness signals this directory does not have.
    ///
    /// This is the AC's sanctioned "not distinguishable here, here is why" outcome.
    ///
    /// The Miss-vs-`InsufficientRouting` boundary is gated on TWO signals (TASK-174):
    ///
    ///   1. a cheap PRE-CHECK `routing_peers() == 0` short-circuits a TOTALLY empty
    ///      routing table to `InsufficientRouting` before issuing any query - it avoids a
    ///      doomed query and a spurious ledger disclosure; and
    ///   2. after the index query, an EMPTY provider set is classified on the NEAR-KEY
    ///      [`QueryReach`] the query actually achieved (how many peers answered the walk
    ///      toward the key), NOT on the total routing count.
    ///
    /// (2) is what raises the old TOTAL-routing bar: a node whose routing table holds
    /// only DEAD entries passes the pre-check (`routing_peers() > 0`) yet reaches nobody
    /// (`answered == 0`), so its empty result is the honest `InsufficientRouting`, not a
    /// false `Miss`. A completed query that DID reach responding peers near the key and
    /// still found no provider is classified as a `Miss` - subject to the partition /
    /// eclipse false-`Miss` limit `crate::QueryReach` documents (reaching this node's
    /// REACHABLE subgraph is not proof of reaching the key's global custodians; that
    /// residue is inherent to a single-node view and is not newly introduced here).
    async fn resolve(&self, key: &ContentKey, max_peers: u32) -> Lookup<Vec<ProviderRecord>> {
        if self.handle.routing_peers().await == 0 {
            return Lookup::Unavailable(Unavailable::InsufficientRouting);
        }

        // We are about to actually consult the DHT: record the disclosure HERE, after
        // the short-circuit, so an InsufficientRouting lookup that never touched the
        // network does not pollute the ledger with a DHT disclosure.
        self.ledger.record_all([
            Exposure::new(Recipient::DhtNode, Disclosed::ContentKey),
            Exposure::new(Recipient::DhtNode, Disclosed::OurNodeId),
        ]);

        // Phase 1: the multi-provider index. AC#1 CONSUMER FAN-OUT BOUND (TASK-154 B1): the
        // kad index walk AGGREGATES provider records from every peer it reaches near the key,
        // so a sybil flood (many forged provider records for one key) can name far more
        // providers than we should chase. The bound is enforced AT THE SOURCE inside the worker
        // (`retain_bounded_provider`): `get_providers` returns at most `max_peers` providers -
        // the smallest-by-RANK subset under a FRESH per-query salt (TASK-214: non-grindable and
        // self-healing across retries, NOT the fixed smallest-by-PeerId a griefer could own for a
        // chosen key) - plus a `truncated` flag telling us whether any named provider was
        // DISCARDED by the bound. So a single lookup costs a
        // bounded number of `get_record` round trips (and bounded exposure) regardless of how
        // many providers were named, and the worker's retained memory is O(max_peers), not
        // O(flood). This is the read-path complement to the store-side
        // `STORE_MAX_PROVIDERS_PER_KEY`. Integrity is untouched - every kept record is still
        // ed25519-verified downstream.
        let ProviderFanOut {
            providers,
            truncated,
            reach,
        } = match self
            .handle
            .get_providers(provider_index_key(key), max_peers)
            .await
        {
            Ok(found) => found,
            Err(QueryFail::Timeout) => return Lookup::Unavailable(Unavailable::DeadlineExceeded),
            Err(QueryFail::Backend(why)) => return Lookup::Unavailable(Unavailable::Backend(why)),
        };
        if providers.is_empty() {
            // A completed index lookup that named no provider WE retained. If nothing was
            // discarded this turns on the NEAR-KEY bar: did the walk reach a responding peer
            // near the key? (TASK-174 - Miss vs InsufficientRouting.) But if the `max_peers`
            // bound discarded EVERY named provider (the degenerate max_peers==0 over a
            // non-empty index), an empty fan-out is NOT an authoritative absence - it is
            // retryable, never a Miss (TASK-154 B2).
            return classify_empty_index(reach, truncated);
        }

        // Phase 2: fetch each provider's signed record from the value store CONCURRENTLY
        // (resolve latency is the max of the fetches, not their sum - which keeps a
        // multi-provider lookup inside its budget). Each is verified with the FROZEN
        // codec (self-verifying ed25519 + SSOT key match + expiry).
        let guarded: Vec<_> = {
            let store = self.store.lock().await;
            providers
                .into_iter()
                .map(|peer| (peer, store.replica_guard(key, &peer)))
                .collect()
        };
        let fetches = guarded.into_iter().map(|(peer, guard)| {
            let handle = self.handle.clone();
            let key = *key;
            async move {
                let outcome = handle
                    .get_record_for(provider_value_key(&key, &peer), Some((key, peer, guard)))
                    .await;
                (peer, outcome)
            }
        });
        let results = futures::future::join_all(fetches).await;

        // Acquire before enqueueing, so at most one blocking job per
        // directory survives cancellation. Keep the state directory locked
        // until its atomic write completes even if the caller times out.
        let mut store = self.store.clone().lock_owned().await;
        let lock = self.state_lock.clone();
        let key = *key;
        let batch = tokio::task::spawn_blocking(move || {
            let _state_lock = lock;
            let now = crate::unix_now();
            let mut assertions = Vec::new();
            let mut consult_failed = false;
            for (peer, outcome) in results {
                match outcome {
                    Ok(Some(bytes)) => match decode_provider_assertion(&bytes, &key, now) {
                        Ok(assertion) => {
                            assertions.push((peer, assertion));
                        }
                        Err(RecordDecodeError::Stale { expiry, now }) => {
                            tracing::debug!(%peer, expiry, now, "expired record");
                        }
                        Err(why) => {
                            // Untrusted hint infrastructure: a malformed/forged value costs
                            // skipping this provider, never a bad answer (Nix re-verifies).
                            tracing::warn!(%peer, %why, "rejecting invalid provider record");
                        }
                    },
                    Ok(None) => {
                        tracing::debug!(%peer, "no value record for indexed provider, skipping");
                    }
                    Err(fail) => {
                        // Could-not-consult: this must NOT let an empty result become Miss.
                        consult_failed = true;
                        tracing::debug!(%peer, ?fail, "value-record consultation failed");
                    }
                }
            }
            let admission = store.admit_batch(assertions, crate::unix_now())?;
            Some((admission, consult_failed))
        })
        .await;
        let Ok(Some((mut admission, consult_failed))) = batch else {
            return Lookup::Unavailable(Unavailable::Backend(
                "provider replay floor unavailable".into(),
            ));
        };
        // Persistence itself may have crossed a signed expiry boundary.
        let now = crate::unix_now();
        admission.records.retain(|record| record.expiry > now);
        if admission.records.is_empty() && admission.capacity_refused {
            return Lookup::Unavailable(Unavailable::Backend(
                "provider replay floor full, valid providers could not be admitted".into(),
            ));
        }
        classify(admission.records, consult_failed, truncated)
    }
}

#[async_trait]
impl ProviderDirectory for Libp2pProviderDirectory {
    async fn find_providers(
        &self,
        key: &ContentKey,
        budget: &DiscoveryBudget,
    ) -> Lookup<Vec<ProviderRecord>> {
        // The deadline is enforced at THIS async boundary. On elapse the resolve future is
        // dropped - and now (TASK-154 S4/B3) that drop CANCELS the underlying kad query rather
        // than leaking it: `SwarmHandle::get_providers`/`get_record` hold a `CancelOnDrop`
        // guard armed for the whole `rx.await`, so dropping this future mid-wait sends the
        // query's `QueryId` on the LOSSLESS cancel channel and the worker `finish()`es the kad
        // walk instead of letting it run to its own `query_timeout` and reply into a dropped
        // receiver. If the future is dropped in the narrow window BEFORE the QueryId even
        // arrives, the worker finishes the query itself (it sees the id-reply receiver closed).
        // The fan-out bound (`budget.max_peers`) is enforced at the source inside the worker
        // (`retain_bounded_provider`) and threaded through `resolve` (see there).
        match tokio::time::timeout(budget.deadline, self.resolve(key, budget.max_peers)).await {
            Ok(lookup) => lookup,
            Err(_elapsed) => Lookup::Unavailable(Unavailable::DeadlineExceeded),
        }
    }

    fn capabilities(&self) -> DirectoryCapabilities {
        // The kad directory is GLOBAL exact-key discovery (a value store that answers
        // WITHOUT the provider online), and it measures its consultation latency (the
        // trait's default batch path times the wall clock). It resolves each key with
        // an independent kad walk under the total deadline rather than a single batched
        // wire round trip, so `batched_roundtrip` is false; it does not yet count its
        // control-plane bytes (`measures_control_bytes` false - an honest "not
        // instrumented", not a claim of zero cost).
        DirectoryCapabilities {
            global: true,
            batched_roundtrip: false,
            measures_latency: true,
            measures_control_bytes: false,
        }
    }

    fn declared_exposure(&self) -> ExposureSurface {
        ExposureSurface::from_exposures([
            Exposure::new(Recipient::DhtNode, Disclosed::ContentKey),
            Exposure::new(Recipient::DhtNode, Disclosed::OurNodeId),
            Exposure::new(Recipient::Bootstrap, Disclosed::OurNodeId),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peer_fabric::{Blake3Digest, NodeId};

    fn a_record() -> ProviderRecord {
        ProviderRecord {
            key: ContentKey::from_bytes([0x01; 32]),
            content: Blake3Digest::from_bytes([0x02; 32]),
            provider: NodeId::from_bytes([0x03; 32]),
            offers: vec![],
            sequence: 1,
            issued_at: 0,
            expiry: 1,
            signature: [0u8; 64],
        }
    }

    #[test]
    fn classify_found_when_any_positive_record() {
        assert!(matches!(
            classify(vec![a_record()], false, false),
            Lookup::Found(records) if records.len() == 1
        ));
        // Even if a consultation ALSO failed, a positive record is still Found.
        assert!(classify(vec![a_record()], true, false).is_found());
        // And a positive record wins even if the fan-out was truncated (we found a live one).
        assert!(classify(vec![a_record()], false, true).is_found());
    }

    #[test]
    fn classify_miss_only_when_healthy_and_empty_and_not_truncated() {
        // No records, no consultation failure, NOTHING discarded -> authoritative absence.
        // This is the only path that may return Miss (TASK-154 B2 direction (b): a genuinely
        // complete, empty lookup still returns Miss - the fix must NOT over-correct into never
        // returning Miss). The proven decentralized_discovery / record_lifecycle negative paths
        // ride exactly this: their budgets (max_peers 20/32) never truncate the handful of
        // providers they hold, so truncated is false and an un-announced key stays a Miss.
        assert!(matches!(classify(Vec::new(), false, false), Lookup::Miss));
    }

    #[test]
    fn classify_unavailable_when_consultation_failed_and_empty() {
        // An empty result that included a consultation FAILURE must be Unavailable, never Miss
        // - or a caller would cache "no provider" for content that is in the DHT. Delete the
        // `consult_failed` branch and this fails.
        match classify(Vec::new(), true, false) {
            Lookup::Unavailable(Unavailable::Backend(_)) => {}
            other => panic!("expected Unavailable(Backend), got {other:?}"),
        }
    }

    #[test]
    fn classify_unavailable_when_truncated_and_all_retained_stale() {
        // TASK-154 B2 direction (a): 17 providers, max_peers=16, the retained 16 all stale /
        // missing but a DISCARDED provider may have been valid. An empty-but-TRUNCATED result
        // must be the RETRYABLE Unavailable, NEVER an authoritative Miss (which would poison
        // negative caching and cross the TCB "a broken peer costs a retry, never a wrong
        // answer" boundary). Delete the `truncated` branch in `classify` and this returns Miss
        // and fails here.
        match classify(Vec::new(), false, true) {
            Lookup::Unavailable(Unavailable::Backend(_)) => {}
            other => panic!("truncated+empty must be retryable Unavailable, got {other:?}"),
        }
    }

    #[test]
    fn classify_empty_index_defers_to_reach_only_when_not_truncated() {
        // The empty-INDEX decision (the walk retained no provider at all).
        //  * genuinely empty (nothing discarded) + reached a peer near the key -> Miss.
        assert!(matches!(
            classify_empty_index::<Vec<ProviderRecord>>(QueryReach { answered: 1 }, false),
            Lookup::Miss
        ));
        //  * genuinely empty + reached nobody -> InsufficientRouting (TASK-174), still not Miss.
        assert!(matches!(
            classify_empty_index::<Vec<ProviderRecord>>(QueryReach { answered: 0 }, false),
            Lookup::Unavailable(Unavailable::InsufficientRouting)
        ));
        //  * the degenerate max_peers==0 over a NON-empty index: providers empty but truncated,
        //    so NOT an authoritative absence even though the walk reached peers. This is the
        //    "max_peers=0 makes every nonempty index an instant Miss" bug (TASK-154 B2). Without
        //    the truncated guard this would be a Miss (answered>0); the guard makes it retryable.
        match classify_empty_index::<Vec<ProviderRecord>>(QueryReach { answered: 5 }, true) {
            Lookup::Unavailable(Unavailable::Backend(_)) => {}
            other => panic!("empty+truncated index must be retryable, got {other:?}"),
        }
    }

    // --- `admit` lifecycle-floor tests (TASK-152 AC#3/#4/#1-consume). Each crafts the
    // assertions a fetch would yield and drives the SAME durable `ProviderRecordSet` the
    // resolver keeps across queries, so a mutation to the guard under test changes the
    // returned record and fails the test.

    use ed25519_dalek::SigningKey;
    use peer_fabric::{
        ProviderRecordSet, ProviderWithdrawal, TransportOffer, sign_provider_record,
        sign_provider_withdrawal,
    };

    fn a_key() -> ContentKey {
        ContentKey::derive_from_signed_nar_hash(&[0x11; 32])
    }
    fn signer(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }
    fn provider_of(sk: &SigningKey) -> NodeId {
        NodeId::from_bytes(sk.verifying_key().to_bytes())
    }
    /// A signed provide from `sk` over `key`, with the native self-serve libp2p offer.
    fn signed_provide(
        sk: &SigningKey,
        key: ContentKey,
        sequence: u64,
        expiry: u64,
    ) -> ProviderAssertion {
        let provider = provider_of(sk);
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
    fn signed_withdraw(
        sk: &SigningKey,
        key: ContentKey,
        sequence: u64,
        expiry: u64,
    ) -> ProviderAssertion {
        ProviderAssertion::Withdraw(sign_provider_withdrawal(
            sk,
            &ProviderWithdrawal {
                key,
                provider: provider_of(sk),
                sequence,
                issued_at: 0,
                expiry,
                signature: [0u8; 64],
            },
        ))
    }
    fn peer_of(sk: &SigningKey) -> PeerId {
        peer_id_of_provider(&provider_of(sk)).expect("valid ed25519 identity")
    }

    #[tokio::test]
    async fn security_sec09_signed_rollback_cannot_hide_a_newer_replica() {
        use crate::swarm::{Node, NodeConfig};
        use std::time::Duration;
        let node = |seed| {
            Node::start(
                NodeConfig::new([seed; 32])
                    .with_network_scope("signed-replica-test")
                    .with_kad_server(true)
                    .with_relay_server(false),
            )
            .unwrap()
        };
        let provider = node(74);
        let reader = node(75);
        let key = a_key();
        let value_key = provider_value_key(&key, &provider.peer_id);
        let sk = signer(74);
        let now = crate::unix_now();
        let signed = |sequence| {
            let mut record = a_record();
            record.key = key;
            record.provider = provider_of(&sk);
            record.offers = vec![TransportOffer::libp2p(record.provider)];
            record.issued_at = now;
            record.expiry = now + 600;
            record.sequence = sequence;
            sign_provider_record(&sk, &record)
        };
        let mut floor = FloorStore::new();
        assert_eq!(
            floor.admit(provider.peer_id, ProviderAssertion::Provide(signed(2)), now),
            Some(signed(2))
        );
        let directory = Libp2pProviderDirectory::with_floor(
            reader.handle.clone(),
            Arc::new(ExposureLedger::new()),
            floor,
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            provider
                .handle
                .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
                .await
                .unwrap();
            let addr = provider.handle.listen_addrs().await.remove(0);
            let _ = provider
                .handle
                .start_providing(provider_index_key(&key))
                .await;
            // Before dialing, seed and verify the two isolated stores. Both
            // signatures verify, but the cached value predates the floor.
            for (host, seq) in [(&reader, 1), (&provider, 3)] {
                let bytes = peer_fabric::encode_provider_record(&signed(seq)).unwrap();
                let _ = host
                    .handle
                    .put_record(value_key.clone(), bytes.clone(), None)
                    .await;
                assert_eq!(
                    host.handle.get_record(value_key.clone()).await.unwrap(),
                    Some(bytes)
                );
            }
            reader
                .handle
                .add_address(provider.peer_id, addr.clone())
                .await;
            reader.handle.dial(addr).await.unwrap();
            reader.handle.bootstrap().await.unwrap();
            let result = directory.resolve(&key, 8).await;
            assert!(
                matches!(&result, Lookup::Found(records) if records == &[signed(3)]),
                "signed stale replica masked sequence 3 behind floor 2: {result:?}"
            );
        })
        .await
        .expect("bounded signed-replica lookup");
    }

    #[tokio::test]
    async fn security_sec09_corrupt_local_value_cannot_hide_a_valid_replica() {
        use crate::swarm::{Node, NodeConfig};
        use std::time::Duration;
        let node = |seed| {
            Node::start(
                NodeConfig::new([seed; 32])
                    .with_network_scope("replica-test")
                    .with_kad_server(true)
                    .with_relay_server(false),
            )
            .unwrap()
        };
        let provider = node(71);
        let key = a_key();
        let value_key = provider_value_key(&key, &provider.peer_id);
        let sk = signer(71);
        assert_eq!(peer_of(&sk), provider.peer_id);
        let mut record = a_record();
        record.key = key;
        record.provider = provider_of(&sk);
        record.offers = vec![TransportOffer::libp2p(record.provider)];
        record.issued_at = crate::unix_now();
        record.expiry = record.issued_at + 600;
        let signed = sign_provider_record(&sk, &record);
        let good = peer_fabric::encode_provider_record(&signed).unwrap();
        let timeout = Duration::from_secs(10);
        tokio::time::timeout(timeout, async {
            provider.handle.listen("/ip4/127.0.0.1/tcp/0".parse().unwrap()).await.unwrap();
            let addr = provider.handle.listen_addrs().await.remove(0);
            // Isolated puts seed only the local store. Network quorum is unavailable
            // until the nodes join. Check the stored bytes independently.
            let _ = provider.handle.start_providing(provider_index_key(&key)).await;
            let _ = provider.handle.put_record(value_key.clone(), good.clone(), None).await;
            for (seed, poisoned) in [(72, false), (73, true)] {
                let reader = node(seed);
                if poisoned {
                    let _ = reader.handle.put_record(value_key.clone(), vec![0], None).await;
                    assert_eq!(reader.handle.get_record(value_key.clone()).await.unwrap(), Some(vec![0]));
                }
                reader.handle.add_address(provider.peer_id, addr.clone()).await;
                reader.handle.dial(addr.clone()).await.unwrap();
                reader.handle.bootstrap().await.unwrap();
                let directory = Libp2pProviderDirectory::new(reader.handle.clone(), Arc::new(ExposureLedger::new()));
                let result = directory.resolve(&key, 8).await;
                assert_eq!(provider.handle.get_record(value_key.clone()).await.unwrap(), Some(good.clone()));
                assert!(matches!(&result, Lookup::Found(records) if records == std::slice::from_ref(&signed)),
                    "poisoned={poisoned}: expected the authentic replica, got {result:?}");
            }
        }).await.expect("bounded two-node lookup");
    }

    async fn scripted_replies(
        mut commands: tokio::sync::mpsc::Receiver<crate::swarm::Command>,
        key: ContentKey,
        expire_first: bool,
        rounds: usize,
    ) {
        use crate::swarm::Command;
        use libp2p::kad;
        use std::time::Duration;
        let peers: Vec<_> = (1..=8).map(|seed| peer_of(&signer(seed))).collect();

        let id = PeerId::random();
        let mut kad = kad::Behaviour::new(id, kad::store::MemoryStore::new(id));
        let mut epoch = None;
        for _ in 0..rounds {
            let Some(Command::RoutingPeers { reply }) = commands.recv().await else {
                panic!("routing")
            };
            reply.send(1).unwrap();
            let Some(Command::GetProviders {
                reply, id_reply, ..
            }) = commands.recv().await
            else {
                panic!("provider index")
            };
            id_reply
                .send(kad.get_providers(provider_index_key(&key)))
                .unwrap();
            reply
                .send(Ok(ProviderFanOut {
                    providers: peers.clone(),
                    truncated: false,
                    reach: QueryReach { answered: 1 },
                }))
                .unwrap();
            for _ in &peers {
                let Some(Command::GetRecord {
                    reply,
                    id_reply,
                    key: value_key,
                    ..
                }) = commands.recv().await
                else {
                    panic!("provider value")
                };
                let n = peers
                    .iter()
                    .position(|p| provider_value_key(&key, p) == value_key)
                    .unwrap();
                id_reply.send(kad.get_record(value_key)).unwrap();
                let now = *epoch.get_or_insert_with(crate::unix_now);
                let expiry = now + if expire_first && n == 0 { 1 } else { 600 };
                let ProviderAssertion::Provide(record) =
                    signed_provide(&signer(u8::try_from(n + 1).unwrap()), key, 2, expiry)
                else {
                    unreachable!()
                };
                let bytes = peer_fabric::encode_provider_record(&record).unwrap();
                if expire_first && n == 7 {
                    // Hold the final sibling until the first signature expires.
                    while crate::unix_now() <= now {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
                reply.send(Ok(Some(bytes))).unwrap();
            }
        }
    }

    async fn saturated_lookup(incumbent: u8) -> (Lookup<Vec<ProviderRecord>>, usize) {
        use crate::swarm::{Node, NodeConfig};
        let mut handle = Node::start(NodeConfig::new([90; 32])).unwrap().handle;
        let commands = handle.test_command_channel();
        let key = a_key();
        let mut store = FloorStore::with_cap(1);
        let now = crate::unix_now();
        let sk = signer(incumbent);
        assert!(
            store
                .admit(peer_of(&sk), signed_provide(&sk, key, 1, now + 600), now)
                .is_some()
        );
        let directory =
            Libp2pProviderDirectory::with_floor(handle, Arc::new(ExposureLedger::new()), store);
        let ((), outcome) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(
                scripted_replies(commands, key, false, 1),
                directory.resolve(&key, 8)
            )
        })
        .await
        .expect("bounded saturated lookup");
        let store = directory.store.lock().await;
        assert!(store.replica_guard(&key, &peer_of(&sk)).is_some());
        (outcome, store.expiry_sweeps)
    }

    #[tokio::test]
    async fn perf25_saturated_floor_is_incomplete_not_authoritative_absence() {
        // Providers 1..8 are valid but every one needs a new slot.
        let (result, _) = saturated_lookup(9).await;
        assert!(
            result.is_unavailable(),
            "valid providers refused for capacity yielded {result:?}"
        );
    }

    #[tokio::test]
    async fn perf25_saturated_fanout_sweeps_once_and_keeps_a_live_answer() {
        // One provider already owns a slot and can advance it despite the cap.
        let (result, sweeps) = saturated_lookup(8).await;
        assert!(
            matches!(result, Lookup::Found(records) if records.len()==1 && records[0].provider==provider_of(&signer(8)) && records[0].sequence==2)
        );
        assert!(
            sweeps <= 1,
            "one fanout swept the entire replay floor {sweeps} times"
        );
    }

    // Feed the real resolver through its command channel. Only the transport
    // is scripted, so signature validation, fanout and durable admission run.
    async fn scripted_fanout(expire_first: bool) -> (Vec<ProviderRecord>, usize, usize, usize) {
        use crate::swarm::{Node, NodeConfig};
        use std::time::Duration;
        let mut handle = Node::start(NodeConfig::new([90; 32])).unwrap().handle;
        let commands = handle.test_command_channel();
        let path = std::env::temp_dir().join(format!("fanout-{}", PeerId::random()));
        let directory =
            Libp2pProviderDirectory::durable(handle, Arc::new(ExposureLedger::new()), path.clone());
        // On this single-thread runtime only a non-blocking resolver lets
        // the independent heartbeat release a paused writer.
        let (started, waiting) = tokio::sync::oneshot::channel();
        let (release, paused) = std::sync::mpsc::channel();
        directory.store.lock().await.pause_save = Some((started, paused));
        let heartbeat = async move {
            waiting.await.unwrap();
            release.send(()).unwrap();
        };
        let key = a_key();
        let worker = scripted_replies(
            commands,
            key,
            expire_first,
            if expire_first { 1 } else { 2 },
        );
        let resolve = async {
            let Lookup::Found(records) = directory.resolve(&key, 8).await else {
                panic!("lookup failed")
            };
            let writes = directory.store.lock().await.save_attempts;
            if !expire_first {
                assert_eq!(
                    directory.resolve(&key, 8).await,
                    Lookup::Found(records.clone())
                );
            }
            let replay_writes = directory.store.lock().await.save_attempts - writes;
            (records, writes, replay_writes)
        };
        let ((), (records, writes, replay_writes), ()) =
            tokio::time::timeout(Duration::from_secs(10), async {
                tokio::join!(worker, resolve, heartbeat)
            })
            .await
            .expect("bounded lookup");
        let persisted = crate::persist::load_floors(&path).unwrap().len();
        let mut restored = FloorStore::durable(path.clone(), 8);
        std::fs::remove_file(&path).unwrap();
        let now = crate::unix_now();
        for seed in 2..=8 {
            let sk = signer(seed);
            assert!(
                restored
                    .admit(peer_of(&sk), signed_provide(&sk, key, 1, now + 600), now)
                    .is_none()
            );
        }
        (records, writes, replay_writes, persisted)
    }

    #[tokio::test]
    async fn security_sec39_expired_during_fanout_is_neither_returned_nor_saved() {
        let (records, _, _, persisted) = scripted_fanout(true).await;
        assert_eq!((records.len(), persisted), (7, 7));
        assert!(
            records
                .iter()
                .all(|r| r.provider != provider_of(&signer(1)))
        );
    }

    #[tokio::test]
    async fn perf12_one_snapshot_per_advancing_fanout_and_zero_on_replay() {
        let (records, writes, replay_writes, persisted) = scripted_fanout(false).await;
        assert_eq!((records.len(), persisted), (8, 8));
        assert_eq!((writes, replay_writes), (1, 0));
    }

    #[test]
    fn admit_returns_a_fresh_provider_record() {
        let mut store = ProviderRecordSet::new();
        let sk = signer(3);
        let key = a_key();
        let admitted = admit(
            &mut store,
            peer_of(&sk),
            signed_provide(&sk, key, 1, 1_000),
            0,
        );
        assert!(admitted.floor_advanced, "a fresh record advances the floor");
        assert_eq!(admitted.record.expect("admitted").sequence, 1);
    }

    #[test]
    fn admit_rejects_a_foreign_provider_spoof() {
        // AC#4 BITE: a record legitimately signed by A, but fetched under B's index entry
        // (B re-stored A's record at B's own composite key). admit must reject it -
        // remove the peer<->provider binding and the spoofed record would be returned.
        let mut store = ProviderRecordSet::new();
        let alice = signer(3);
        let bob = signer(4);
        let key = a_key();
        let foreign = signed_provide(&alice, key, 1, 1_000); // signed by Alice
        assert!(
            admit(&mut store, peer_of(&bob), foreign, 0)
                .record
                .is_none(),
            "a third-party record stored under the wrong provider key is rejected"
        );
    }

    #[test]
    fn admit_rejects_a_replayed_or_rolled_back_record() {
        // AC#3 BITE: the durable floor advances to seq 5; a later fetch of the OLD seq-3
        // record (a replay / rollback the DHT served) loses to the floor and is not
        // returned. Remove the store.apply gate and the stale record would be returned.
        let mut store = ProviderRecordSet::new();
        let sk = signer(3);
        let peer = peer_of(&sk);
        let key = a_key();
        assert!(
            admit(&mut store, peer, signed_provide(&sk, key, 5, 1_000), 0)
                .record
                .is_some()
        );
        assert!(
            admit(&mut store, peer, signed_provide(&sk, key, 3, 1_000), 0)
                .record
                .is_none(),
            "a replayed / rolled-back older record must lose to the monotonic floor"
        );
        // And the newer record's floor persists: re-fetching seq 5 (identical) is still live.
        assert!(
            admit(&mut store, peer, signed_provide(&sk, key, 5, 1_000), 0)
                .record
                .is_some()
        );
    }

    #[test]
    fn admit_tombstones_on_withdrawal_and_blocks_resurrection() {
        // AC#1-consume + AC#3 BITE: after a fetched withdrawal (seq 2) tombstones the slot,
        // the provider is no longer returned AND a replay of the old seq-1 record cannot
        // resurrect it. Mutation: make the Withdrawn arm return the record and the
        // withdrawn provider is still Found; drop the floor and the replay resurrects.
        let mut store = ProviderRecordSet::new();
        let sk = signer(3);
        let peer = peer_of(&sk);
        let key = a_key();
        assert!(
            admit(&mut store, peer, signed_provide(&sk, key, 1, 10_000), 0)
                .record
                .is_some()
        );
        assert!(
            admit(&mut store, peer, signed_withdraw(&sk, key, 2, 10_000), 0)
                .record
                .is_none(),
            "a withdrawal is a tombstone, not a live record"
        );
        assert!(
            admit(&mut store, peer, signed_provide(&sk, key, 1, 10_000), 0)
                .record
                .is_none(),
            "a replay of the pre-withdrawal record must NOT resurrect the provider"
        );
    }

    #[test]
    fn admit_is_idempotent_on_refresh() {
        // A provider periodically re-announcing the byte-identical current record keeps
        // being returned (Idempotent -> live), not dropped as a conflict.
        let mut store = ProviderRecordSet::new();
        let sk = signer(3);
        let peer = peer_of(&sk);
        let key = a_key();
        assert!(
            admit(&mut store, peer, signed_provide(&sk, key, 4, 1_000), 0)
                .record
                .is_some()
        );
        assert!(
            admit(&mut store, peer, signed_provide(&sk, key, 4, 1_000), 0)
                .record
                .is_some(),
            "an idempotent refresh stays live"
        );
    }

    #[test]
    fn admit_rejects_over_cap_ttl_for_provide_and_withdraw_but_accepts_exact_cap() {
        let mut store = ProviderRecordSet::new();
        let sk = signer(9);
        let peer = peer_of(&sk);
        let key = a_key();
        let now = 1_000_000u64;
        let cap = crate::announcer::MAX_RECORD_TTL_SECS;

        // 1 second over the 24h cap: rejected without advancing the floor.
        let over_cap_provide = admit(
            &mut store,
            peer,
            signed_provide(&sk, key, 10, now + cap + 1),
            now,
        );
        assert!(
            over_cap_provide.record.is_none(),
            "consumer must reject a positive record whose TTL exceeds MAX_RECORD_TTL_SECS"
        );
        assert!(
            !over_cap_provide.floor_advanced,
            "a rejected over-cap provide must not advance the floor"
        );
        assert_eq!(store.slot_count(), 0);

        // Over-cap withdrawal tombstone is likewise rejected so an attacker cannot pin a slot
        // with an immortal tombstone.
        let over_cap_withdraw = admit(
            &mut store,
            peer,
            signed_withdraw(&sk, key, 11, now + cap + 1),
            now,
        );
        assert!(over_cap_withdraw.record.is_none());
        assert!(
            !over_cap_withdraw.floor_advanced,
            "a rejected over-cap withdrawal must not advance the floor"
        );
        assert_eq!(store.slot_count(), 0);

        // Exact boundary (expiry == now + MAX_RECORD_TTL_SECS) is admitted normally.
        let at_cap = admit(
            &mut store,
            peer,
            signed_provide(&sk, key, 1, now + cap),
            now,
        );
        assert!(
            at_cap.record.is_some(),
            "a record expiring exactly at the TTL cap must be admitted"
        );
        assert!(at_cap.floor_advanced);
    }
}
