//! [`Libp2pAvailabilityAnnouncer`] - publishes an already-signed
//! [`ProviderRecord`] into the DHT (the HYBRID: `start_providing` the index +
//! `put_record` the signed value). Eligibility and signing of the POSITIVE record are
//! decided ABOVE the seam; the announcer only encodes the frozen record and publishes
//! it under its budget.
//!
//! WITHDRAWAL is different (TASK-152, AC#1): the seam's [`AvailabilityAnnouncer::withdraw`]
//! is handed only a [`ContentKey`], not a signed tombstone, so the backend must MINT the
//! signed [`ProviderWithdrawal`] itself. It can, because this is self-serve v1: a node's
//! libp2p identity IS the ed25519 secret that signs its records, so the announcer holds
//! the exact key material to sign a withdrawal of ITS OWN record - and it only ever
//! withdraws records it itself announced. The tombstone is `put_record`-ed on the SAME
//! composite value key the record lives under, so a resolver's `get_record` returns the
//! tombstone, the frozen record_store applies it as Withdrawn, and the provider stops
//! being returned.
//!
//! ## Retraction: what TASK-176 built, and what it does NOT yet guarantee
//!
//! Two MECHANISMS were added; read their scope precisely (the TASK-152 limits are
//! narrowed on the SENDER side, not closed end-to-end on the network):
//!   * DURABLE SEQUENCE (TASK-176 #1) - PRODUCTION-WIRED (TASK-185). The per-key sequence
//!     floor is persisted (the `durable` constructor) so a restarted provider re-seeds it and
//!     allocates `last.sequence + 1` rather than losing at sequence 1. The shipped
//!     `daemon-libp2p` now routes to the durable announcer whenever `--libp2p-state-dir` is
//!     set, and mints POSITIVE records at a durably-allocated sequence
//!     ([`Libp2pFabric::next_announce_sequence`](crate::Libp2pFabric::next_announce_sequence)),
//!     NOT a hardcoded `1`, so a restarted provider's withdrawal supersedes. And announce is
//!     SAVE-BEFORE-PUBLISH: the floor is persisted fail-closed BEFORE the DHT publish (AC#3),
//!     so a crash cannot expose a record whose sequence was not durably recorded.
//!   * TTL CAP + TOMBSTONE ARITHMETIC (TASK-176 #2) - a SENDER POLICY + a LOCAL pin, NOT a
//!     network invariant. `announce` REJECTS a record whose own TTL exceeds
//!     [`MAX_RECORD_TTL_SECS`], and a compile-time assert pins
//!     `MIN_TOMBSTONE_TTL_SECS >= MAX_RECORD_TTL_SECS`, so a tombstone THIS announcer mints
//!     outlives any record THIS announcer published. That is the whole guarantee. It is NOT
//!     an end-to-end no-resurrection invariant: CONSUMERS do not enforce the cap, so a
//!     non-conforming (or malicious) provider can `put_record` a value with a `>cap` expiry
//!     that this node's fixed tombstone floor does NOT outlive. Consumer-side cap
//!     enforcement is TASK-188 (F5, the record-lifecycle hardening follow-up). `withdraw`
//!     returns `Ok` meaning "the tombstone was published", never "every cache is provably
//!     retracted".

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ed25519_dalek::SigningKey;
use libp2p::PeerId;
use peer_fabric::{
    AnnounceBudget, AnnounceError, AvailabilityAnnouncer, Blake3Digest, ContentKey, Disclosed,
    Exposure, ExposureLedger, ExposureSurface, NodeId, ProviderRecord, ProviderWithdrawal,
    PublicationEligibility, PublicationWitness, Receipt, Recipient, decode_provider_assertion,
    encode_provider_record, encode_provider_withdrawal, sign_provider_withdrawal,
};

use crate::keys::{provider_index_key, provider_value_key};
use crate::swarm::SwarmHandle;

/// The maximum record TTL (`expiry - now`) THIS announce will publish, in seconds
/// (TASK-176 #2). This is a SENDER-SIDE policy only: `announce` REJECTS (fail fast) a
/// record whose TTL exceeds it, because the record is SIGNED above the seam and the
/// backend cannot clamp its expiry without invalidating the signature. 24h is a generous
/// refresh cadence for a stable provider (well above kad's own republish interval). It
/// makes the tombstone floor below outlive any record THIS announcer published - it does
/// NOT bind other providers: a CONSUMER does not enforce this cap, so a non-conforming
/// provider can still `put_record` a `>cap` expiry (consumer-side enforcement is TASK-188).
pub const MAX_RECORD_TTL_SECS: u64 = 86_400;

/// The FLOOR lifetime, in seconds, a minted withdrawal tombstone is given when the
/// retracted record's own remaining TTL is shorter or unknown. A tombstone should outlive
/// the record it retracts, else a cache resurrects the record after the tombstone lapses
/// but before the record's own expiry. Set to [`MAX_RECORD_TTL_SECS`] so that FOR RECORDS
/// THIS ANNOUNCER PUBLISHED the bound holds: such a record announced at `t0` has
/// `expiry <= t0 + MAX_RECORD_TTL_SECS` (the announce cap), and a withdrawal at `now >= t0`
/// mints a tombstone with `expiry >= now + MAX_RECORD_TTL_SECS >= record.expiry` - even
/// POST-RESTART. This narrows the TASK-152 resurrection window ON THE SENDER SIDE. It does
/// NOT close it network-wide: a record put by a provider that did NOT honor the cap has an
/// expiry this fixed floor need not outlive (TASK-188).
const MIN_TOMBSTONE_TTL_SECS: u64 = MAX_RECORD_TTL_SECS;

/// COMPILE-TIME pin of the LOCAL tombstone-arithmetic invariant (TASK-176 #2): the
/// tombstone floor must be `>=` the record-TTL cap, or a max-TTL record THIS announcer
/// published just before a post-restart withdrawal would outlive its own tombstone. This
/// pins the SENDER-SIDE arithmetic (not a network guarantee - consumers do not enforce the
/// cap; TASK-188); it fails the build the moment someone lowers the floor below the cap.
const _: () = assert!(
    MIN_TOMBSTONE_TTL_SECS >= MAX_RECORD_TTL_SECS,
    "the withdrawal tombstone floor must outlive the longest record TTL, or a \
     post-restart withdrawal leaves a resurrection window against a max-TTL record"
);

/// The kad-backed [`AvailabilityAnnouncer`].
///
/// ## The eligibility authority is SEALED TO THE FABRIC (TASK-231 FIX A, codex NO-GO)
///
/// The constructors ([`new`](Libp2pAvailabilityAnnouncer::new) /
/// [`durable`](Libp2pAvailabilityAnnouncer::durable)) are `pub(crate)`, so
/// [`crate::Libp2pFabric`] assembly is the SOLE place an announcer is built and the ONLY input
/// of its [`PublicationEligibility`] authority. An external caller CANNOT construct a SECOND
/// announcer over a public fabric's [`SwarmHandle`] with a weaker (`AdmitAll`) authority to
/// shadow the fabric's - the authority is a property of the fabric/node (the operator mode fixed
/// at assembly), not re-suppliable at announcer construction. Combined with the `pub(crate)`
/// `put_record`/`start_providing` seal (TASK-100), the ONLY path from an external caller to the
/// DHT is the fabric's own announcer with the fabric's own authority.
///
/// This is a COMPILE-TIME seal - the doc-test below fails to build (E0624, "associated function
/// is private") because `new` is not externally reachable:
///
/// ```compile_fail,E0624
/// // `new` is pub(crate): an external caller cannot construct a shadow announcer with its own
/// // (weaker) authority. Only `Libp2pFabric` assembly builds an announcer.
/// let _ctor = fabric_libp2p::Libp2pAvailabilityAnnouncer::new;
/// ```
pub struct Libp2pAvailabilityAnnouncer {
    handle: SwarmHandle,
    ledger: Arc<ExposureLedger>,
    /// The PER-FABRIC publication-eligibility authority (TASK-231, AC#2). Consulted
    /// FAIL-CLOSED on the record a [`PublicationWitness`] carries BEFORE any
    /// `start_providing`/`put_record`, so this announcer publishes ONLY what its OWN authority
    /// admits - even a witness minted by a MORE PERMISSIVE authority (e.g. an `AdmitAll`
    /// LAN-door witness handed to a public announcer) is refused here. The authority IS the
    /// node's audience: a public provider holds the `PublicNarAllowlist`-backed decision, a
    /// genuinely-isolated LAN node an explicit `AdmitAllPublication`, and the fail-closed
    /// default is `RefusePublication` (no announcer without an authority). This is the
    /// load-bearing adapter invariant; the witness is the seam-level compile-time proof on top.
    eligibility: Arc<dyn PublicationEligibility>,
    /// This node's identity - the announcer only publishes ITS OWN records (self-serve
    /// v1). The `peer_id` keys the value store; `node_id` is checked against the
    /// record's `provider`.
    node_id: NodeId,
    peer_id: PeerId,
    /// The ed25519 secret that IS this node's identity, used to SIGN withdrawal
    /// tombstones (AC#1). Same key whose verifying key equals `node_id`.
    signing_key: SigningKey,
    /// The highest sequence and longest expiry published per key, so a withdrawal
    /// can be minted at a STRICTLY NEWER sequence than the record it retracts (the frozen
    /// monotonic rule) and given a tombstone lifetime that covers the record's remaining
    /// TTL. DURABLY backed by `seq_path` when set (TASK-176 #1): a restarted provider
    /// re-seeds this map from disk, so its withdrawal supersedes (rather than losing at
    /// sequence 1 to) a consumer already at the record's real sequence. When `seq_path`
    /// is `None` it is in-memory only (a restart loses it). Guarded by a std Mutex; only
    /// ever held for the synchronous update.
    /// The durable per-key sequence floor + its SERIALIZED persistence (TASK-285 HIGH-1). Concurrent
    /// announce paths (initial announce, announce-after-fetch, seed re-sign) all persist through this
    /// one serialized writer, so none can race the atomic rename and drop another key's advance.
    floor: Arc<DurableSeqFloor>,
}

/// Independent high-water marks for minting a strictly-newer, long-enough withdrawal.
#[derive(Debug, Clone, Copy)]
struct LastPublished {
    sequence: u64,
    expiry: u64,
}

impl LastPublished {
    fn advance(&mut self, sequence: u64, expiry: u64) {
        self.sequence = self.sequence.max(sequence);
        self.expiry = self.expiry.max(expiry);
    }
}

#[cfg(kani)]
#[kani::proof]
fn proof_security_sec42_sequence_lifetime() {
    let a = LastPublished {
        sequence: kani::any(),
        expiry: kani::any(),
    };
    let b = LastPublished {
        sequence: kani::any(),
        expiry: kani::any(),
    };
    let now: u64 = kani::any();
    let mut forward = a;
    forward.advance(b.sequence, b.expiry);
    let mut reverse = b;
    reverse.advance(a.sequence, a.expiry);
    assert!(forward.sequence == reverse.sequence);
    assert!(forward.expiry == reverse.expiry);
    assert!(forward.sequence >= a.sequence && forward.sequence >= b.sequence);
    assert!(forward.sequence == a.sequence || forward.sequence == b.sequence);
    assert!((forward.expiry > now) == (a.expiry > now || b.expiry > now));
}

/// The durable per-key SEQUENCE FLOOR + its serialized persistence (TASK-185 / TASK-285 HIGH-1).
///
/// The writer serializes checkpoints and incremental saves. Minting uses
/// a separate map lock which is never held across filesystem operations.
struct DurableSeqFloor {
    cap: usize,
    // At most one blocking job per floor, including when a caller is cancelled.
    writer: Arc<tokio::sync::Mutex<()>>,
    pending: Arc<tokio::sync::Semaphore>,
    // A non-cancellable write must not race a new node using the same files.
    _state_lock: Option<Arc<crate::persist::StateDirLock>>,
    /// The per-key floor (allocation basis for the next positive sequence, and the
    /// withdrawal-sequencing floor). Guarded by a std Mutex; only ever held for a synchronous
    /// map update or snapshot.
    announced: Mutex<HashMap<ContentKey, LastPublished>>,
    /// Serializes `snapshot + write` so concurrent savers cannot race the atomic rename and drop a
    /// key's durable advance. DISTINCT from `announced` (no lock-ordering coupling on the map path).
    persist_lock: Mutex<Option<crate::persist::SequenceJournal>>,
    // Before a reclaimed key starts at one, remove all rows from its old epoch.
    reclaimed: std::sync::atomic::AtomicBool,
    /// The durable per-key sequence file, or `None` for an in-memory-only floor (a restart loses it).
    seq_path: Option<PathBuf>,
}

impl DurableSeqFloor {
    fn empty() -> Self {
        Self {
            cap: crate::floor_store::DEFAULT_STORE_CAP,
            writer: Arc::default(),
            pending: Arc::new(tokio::sync::Semaphore::new(
                crate::floor_store::DEFAULT_STORE_CAP,
            )),
            _state_lock: None,
            announced: Mutex::default(),
            persist_lock: Mutex::new(Some(crate::persist::SequenceJournal::default())),
            reclaimed: std::sync::atomic::AtomicBool::new(false),
            seq_path: None,
        }
    }

    fn from_disk(
        path: PathBuf,
        lock: Arc<crate::persist::StateDirLock>,
        cap: usize,
    ) -> std::io::Result<Self> {
        let journal = crate::persist::SequenceJournal::existing(&path)?;
        let entries = crate::persist::load_seqs_checked(&path, crate::unix_now(), cap)?;
        journal.validate(&path)?;
        let announced = entries
            .into_iter()
            .map(|(key, sequence, expiry)| (key, LastPublished { sequence, expiry }))
            .collect();
        Ok(Self {
            cap,
            _state_lock: Some(lock),
            persist_lock: Mutex::new(Some(journal)),
            announced: Mutex::new(announced),
            seq_path: Some(path),
            ..Self::empty()
        })
    }

    /// Bound both waiters and submitted blocking jobs. Keep the writer guard
    /// inside the job so dropping its JoinHandle cannot start a second writer.
    async fn save_before_publish(
        self: &Arc<Self>,
        key: ContentKey,
        sequence: u64,
        expiry: u64,
    ) -> Result<(), AnnounceError> {
        if self.seq_path.is_none() {
            return self.advance(&key, sequence, expiry);
        }
        let pending = self
            .pending
            .clone()
            .try_acquire_owned()
            .map_err(|_| AnnounceError::Persist("sequence writer queue full".into()))?;
        // Reserve before yielding so other minting paths see the new sequence.
        self.advance(&key, sequence, expiry)?;
        let writer = self.writer.clone().lock_owned().await;
        let floor = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let _guards = (pending, writer);
            floor
                .persist_checked(key)
                .map_err(|e| AnnounceError::Persist(e.to_string()))
        })
        .await
        .map_err(|e| AnnounceError::Persist(e.to_string()))??;
        if expiry <= crate::unix_now() {
            return Err(AnnounceError::Rejected(
                "assertion expired during persistence".into(),
            ));
        }
        Ok(())
    }

    /// The next durably-allocated POSITIVE sequence for `key`: `last + 1`, or 1 if never published.
    /// Returns `None` if the counter has reached `u64::MAX` rather than wrapping.
    fn checked_next_sequence(&self, key: &ContentKey) -> Option<u64> {
        let last = self
            .announced
            .lock()
            .expect("announced-sequence mutex poisoned")
            .get(key)
            .map(|last| last.sequence);
        peer_fabric::next_sequence(last)
    }

    /// The next durably-allocated POSITIVE sequence for `key`: `last + 1`, or 1 if never published.
    /// PURE read; the reservation is made durable by [`persist_checked`](Self::persist_checked).
    /// Saturates at `u64::MAX` instead of wrapping to `0` if the counter is exhausted.
    fn next_sequence(&self, key: &ContentKey) -> u64 {
        self.checked_next_sequence(key).unwrap_or(u64::MAX)
    }

    /// Whether this floor has ever recorded `key` (the self-serve set a withdrawal may retract).
    fn contains(&self, key: &ContentKey) -> bool {
        self.announced
            .lock()
            .expect("announced-sequence mutex poisoned")
            .contains_key(key)
    }

    /// The sequence and expiry guards for minting a strictly-newer withdrawal.
    fn last_published(&self, key: &ContentKey) -> Option<LastPublished> {
        self.announced
            .lock()
            .expect("announced-sequence mutex poisoned")
            .get(key)
            .copied()
    }

    /// MONOTONICALLY advance `key`'s floor to `(sequence, expiry)` — only forward (`>=`), so a
    /// concurrent re-announce never regresses it. In-memory only; call `persist_*` to make durable.
    fn advance(&self, key: &ContentKey, sequence: u64, expiry: u64) -> Result<(), AnnounceError> {
        let mut announced = self
            .announced
            .lock()
            .expect("announced-sequence mutex poisoned");
        let cap = self.cap;
        if announced.len() >= cap && !announced.contains_key(key) {
            let now = crate::unix_now();
            announced.retain(|_, slot| slot.expiry > now);
            if announced.len() < cap {
                self.reclaimed
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            if announced.len() >= cap {
                return Err(AnnounceError::Rejected(
                    "all provider sequence guards are live at capacity".into(),
                ));
            }
        }
        let slot = announced
            .entry(*key)
            .or_insert(LastPublished { sequence, expiry });
        // Concurrent advances may arrive out of order. Neither a shorter
        // refresh nor a late completion can shorten the restart guard.
        slot.advance(sequence, expiry);
        Ok(())
    }

    /// Snapshot the per-key floor for serialization (taken under the map lock, written outside it).
    fn snapshot(&self) -> Vec<(ContentKey, u64, u64)> {
        self.announced
            .lock()
            .expect("announced-sequence mutex poisoned")
            .iter()
            .map(|(key, last)| (*key, last.sequence, last.expiry))
            .collect()
    }

    fn persist_checked(&self, key: ContentKey) -> std::io::Result<()> {
        self.persist_checked_hooked(key, || {})
    }

    fn persist_checked_hooked(
        &self,
        key: ContentKey,
        after_snapshot: impl FnOnce(),
    ) -> std::io::Result<()> {
        let Some(path) = &self.seq_path else {
            return Ok(());
        };
        let mut writer = self
            .persist_lock
            .lock()
            .expect("persist-serialize mutex poisoned");
        // A failed write or sync could leave a torn suffix. Never append
        // another line to it. Only a fresh validated reload may resume.
        let mut journal = writer
            .take()
            .ok_or_else(|| std::io::Error::other("sequence writer failed previously"))?;
        journal.validate(path)?;
        let latest = self.last_published(&key);
        let reclaimed = self
            .reclaimed
            .swap(false, std::sync::atomic::Ordering::AcqRel);
        if journal.needs_checkpoint(self.cap) || reclaimed {
            let snapshot = self.snapshot();
            after_snapshot();
            journal.checkpoint(path, &snapshot)?;
        } else if let Some(last) = latest {
            after_snapshot();
            journal.append(path, key, last.sequence, last.expiry)?;
        }
        *writer = Some(journal);
        if latest.is_none() {
            return Err(std::io::Error::other(
                "sequence guard expired before persistence",
            ));
        }
        Ok(())
    }
}

impl Libp2pAvailabilityAnnouncer {
    /// An announcer driving `handle` for the node identified by `node_id`/`peer_id`,
    /// signing its own withdrawals with `signing_key` (whose verifying key MUST equal
    /// `node_id` - a debug-asserted self-serve invariant).
    ///
    /// `pub(crate)` (TASK-231 FIX A): only [`crate::Libp2pFabric`] assembly builds an announcer,
    /// so its `eligibility` authority is sealed to the fabric and cannot be shadowed by an
    /// externally-constructed announcer with a weaker authority.
    pub(crate) fn new(
        handle: SwarmHandle,
        ledger: Arc<ExposureLedger>,
        node_id: NodeId,
        peer_id: PeerId,
        signing_key: SigningKey,
        eligibility: Arc<dyn PublicationEligibility>,
    ) -> Self {
        let cap = handle.local_value_cap;
        Self::build(
            handle,
            ledger,
            node_id,
            peer_id,
            signing_key,
            eligibility,
            DurableSeqFloor {
                cap,
                ..DurableSeqFloor::empty()
            },
        )
    }

    /// An announcer whose per-key sequence floor is DURABLY backed by `seq_path`
    /// (TASK-176 #1): re-seeded at startup and re-flushed on every announce/withdraw, so
    /// a restarted provider's withdrawal is network-effective instead of silently losing
    /// at sequence 1. `pub(crate)` (TASK-231 FIX A): see [`new`](Libp2pAvailabilityAnnouncer::new).
    pub(crate) fn durable(
        handle: SwarmHandle,
        ledger: Arc<ExposureLedger>,
        node_id: NodeId,
        peer_id: PeerId,
        signing_key: SigningKey,
        eligibility: Arc<dyn PublicationEligibility>,
        state: (PathBuf, Arc<crate::persist::StateDirLock>),
    ) -> std::io::Result<Self> {
        let cap = handle.local_value_cap;
        Ok(Self::build(
            handle,
            ledger,
            node_id,
            peer_id,
            signing_key,
            eligibility,
            DurableSeqFloor::from_disk(state.0, state.1, cap)?,
        ))
    }

    fn build(
        handle: SwarmHandle,
        ledger: Arc<ExposureLedger>,
        node_id: NodeId,
        peer_id: PeerId,
        signing_key: SigningKey,
        eligibility: Arc<dyn PublicationEligibility>,
        floor: DurableSeqFloor,
    ) -> Self {
        // HARD assert (not debug_assert): this is a signing surface on a data-integrity
        // path. A mismatched key would sign tombstones whose `provider` does not derive to
        // the composite value key's PeerId, so every consumer's binding check rejects them
        // and withdrawals SILENTLY never work - a fail-closed we must catch in release too,
        // at construction, not discover as an inexplicable non-retraction in the field.
        assert_eq!(
            NodeId::from_bytes(signing_key.verifying_key().to_bytes()),
            node_id,
            "announcer signing key must be this node's identity (self-serve v1)"
        );
        Libp2pAvailabilityAnnouncer {
            handle,
            ledger,
            eligibility,
            node_id,
            peer_id,
            signing_key,
            floor: Arc::new(floor),
        }
    }

    /// The next durably-allocated POSITIVE sequence for `key` (TASK-185, AC#2): strictly
    /// greater than the last record this announcer published for it, or 1 if it never
    /// published for `key`. In the DURABLE case the floor was re-seeded from disk at
    /// construction, so a RESTARTED provider allocates `last + 1` and its next record is
    /// strictly newer than every record it previously published - the production monotonic
    /// allocator that replaces the daemon's hardcoded `sequence: 1` mint (which self-rolled-
    /// back after a restart, the F3 defect). PURE read; the actual reservation happens when
    /// [`announce`](AvailabilityAnnouncer::announce) persists the floor before publishing.
    pub fn next_sequence(&self, key: &ContentKey) -> u64 {
        self.floor.next_sequence(key)
    }

    /// Mint a SIGNED withdrawal tombstone that STRICTLY SUPERSEDES the last record this
    /// announcer published for `key`, reading the tracked floor. Returns `None` if the
    /// sequence counter is exhausted at `u64::MAX`.
    fn mint_withdrawal(&self, key: &ContentKey, now: u64) -> Option<ProviderWithdrawal> {
        let last = self.floor.last_published(key);
        mint_withdrawal(&self.signing_key, key, last, now)
    }
}

/// Mint a SIGNED withdrawal tombstone that strictly supersedes `last` (the last record
/// published for `key`, or `None` if never published). PURE over its inputs, so the
/// sequence/expiry choice is unit-testable without a live DHT or a swarm handle:
///   * sequence = `next_sequence(last.sequence)` (`None` on `u64::MAX`, never wraps);
///   * expiry = MAX(the retracted record's own expiry, `now + MIN_TOMBSTONE_TTL_SECS`),
///     so the tombstone is never itself already-expired AND, when `last` is known,
///     outlives the record it retracts.
fn mint_withdrawal(
    signing_key: &SigningKey,
    key: &ContentKey,
    last: Option<LastPublished>,
    now: u64,
) -> Option<ProviderWithdrawal> {
    let sequence = peer_fabric::next_sequence(last.map(|l| l.sequence))?;
    let expiry = last
        .map(|l| l.expiry)
        .unwrap_or(0)
        .max(now.saturating_add(MIN_TOMBSTONE_TTL_SECS));
    // `sign_provider_withdrawal` overwrites `provider` from the key, so the unsigned
    // template leaves it zero; the result names the signer and is self-verifying.
    Some(sign_provider_withdrawal(
        signing_key,
        &ProviderWithdrawal {
            key: *key,
            provider: NodeId::from_bytes([0u8; 32]),
            sequence,
            issued_at: now,
            expiry,
            signature: [0u8; 64],
        },
    ))
}

#[async_trait]
impl AvailabilityAnnouncer for Libp2pAvailabilityAnnouncer {
    async fn announce(
        &self,
        witness: &PublicationWitness,
        budget: &AnnounceBudget,
    ) -> Result<Receipt, AnnounceError> {
        let record = witness.record();

        // TASK-231 (AC#2) - THE load-bearing adapter invariant: consult THIS fabric's OWN
        // publication-eligibility authority FAIL-CLOSED before anything else, so no record this
        // authority refuses can reach `start_providing`/`put_record` below. The witness proves
        // SOME authority admitted the record, but a public announcer re-checks with its OWN
        // (allowlist-backed) authority, so a permissive `AdmitAll` LAN-door witness carrying an
        // UNALLOWLISTED record is REFUSED here rather than published to the public DHT. Removing
        // this consult is the mutation the security bite catches (an unallowlisted-but-signed
        // record would then reach the wire).
        self.eligibility
            .admit(record)
            .map_err(AnnounceError::Ineligible)?;

        // Self-serve v1: a node publishes only records it itself signed, or the
        // composite value key (derived from OUR peer id) would not match what a
        // resolver computes from the provider `get_providers` returns. Fail fast on a
        // caller that hands us someone else's record.
        if record.provider != self.node_id {
            return Err(AnnounceError::Rejected(format!(
                "record provider {} is not this node {} (self-serve v1)",
                record.provider, self.node_id
            )));
        }

        // Reconcile the record's expiry with the store TTL (AC#6): the stored value
        // must not outlive what the provider signed. Reject an already-expired record
        // on the sender (fail fast) - publishing a stale value is a caller bug.
        let now = crate::unix_now();
        if record.expiry <= now {
            return Err(AnnounceError::Rejected(format!(
                "record already expired (expiry {} <= now {})",
                record.expiry, now
            )));
        }
        // Bound the record TTL (TASK-176 #2): an over-cap expiry is REJECTED, not clamped
        // - the record is signed above the seam, so clamping would invalidate the
        // signature. Fail fast on the sender with the cap, so the caller re-signs a
        // shorter-lived record. This SENDER-SIDE bound is what lets the tombstone floor
        // (>= the cap) outlive any record THIS node published; it does NOT bind other
        // providers (consumers do not enforce the cap - TASK-188).
        if record.expiry - now > MAX_RECORD_TTL_SECS {
            return Err(AnnounceError::Rejected(format!(
                "record TTL {}s exceeds the {}s cap (expiry {} at now {}); \
                 sign a shorter-lived record",
                record.expiry - now,
                MAX_RECORD_TTL_SECS,
                record.expiry,
                now
            )));
        }
        let expires = Some(Instant::now() + Duration::from_secs(record.expiry - now));

        // Encode the FROZEN wire form (rejects an over-cap / non-canonical record on
        // the sender - fail fast before publishing).
        let value =
            encode_provider_record(record).map_err(|e| AnnounceError::Rejected(e.to_string()))?;

        // TASK-100 (codex BLOCKER, AC#6 half): VERIFY the record's ed25519 signature BEFORE
        // publishing, so a zero-signature / unverifiable self-provider record can never reach
        // the kad DHT (`start_providing`/`put_record` below). The encode step copies the
        // signature verbatim without checking it; here we re-parse the encoded value through
        // the FROZEN self-verifying decoder (`verify_strict` over the signing preimage, keyed
        // by the provider NodeId that MUST equal this node). A bad/zero signature fails closed
        // as `Rejected`, not published. This is an adapter INVARIANT: no announce path (public
        // or LAN) can publish an unsigned record, regardless of how it was routed here.
        decode_provider_assertion(&value, &record.key, now).map_err(|e| {
            AnnounceError::Rejected(format!("record failed signature self-verification: {e}"))
        })?;

        self.ledger.record_all([
            Exposure::new(Recipient::DhtNode, Disclosed::ContentKey),
            Exposure::new(Recipient::DhtNode, Disclosed::OurNodeId),
            Exposure::new(Recipient::DhtNode, Disclosed::OurAddress),
        ]);

        let key = record.key;
        let index_key = provider_index_key(&key);
        let value_key = provider_value_key(&key, &self.peer_id);

        // AC#3 (TASK-185) SAVE-BEFORE-PUBLISH: record this positive record's (sequence,
        // expiry) into the per-key floor and PERSIST it FAIL-CLOSED *before* announcing to
        // the DHT. A crash after publish must never expose a record whose sequence we did not
        // durably record - else a restart re-seeds a floor below it, re-mints an already-
        // published sequence, and the provider self-rolls-back (the F3 hazard). We advance to
        // MAX(existing, record) so a concurrent re-announce never regresses the floor.
        //
        // The floor is advanced even if the publish below then fails or times out: a
        // persisted-but-unpublished sequence is only ever SKIPPED (a gap), never reused - the
        // monotonic allocator's safe direction. (Previously this map was updated only AFTER a
        // successful publish, which is exactly the publish-before-save ordering TASK-185
        // closes.)
        self.floor
            .save_before_publish(key, record.sequence, record.expiry)
            .await?;

        let publish = async {
            // The multi-provider index (so a resolver's get_providers finds us).
            self.handle
                .start_providing(index_key)
                .await
                .map_err(AnnounceError::Unreachable)?;
            // The signed record in the value store (learnable offline), expiring no
            // later than the provider signed.
            self.handle
                .put_record(value_key, value, expires)
                .await
                .map_err(AnnounceError::Unreachable)?;
            Ok(Receipt::new("libp2p-kad"))
        };

        // The per-key floor was already advanced and durably persisted above (save-before-
        // publish), so a successful publish needs no further bookkeeping.
        match tokio::time::timeout(budget.deadline, publish).await {
            Ok(Ok(receipt)) => Ok(receipt),
            Ok(Err(e)) => Err(e),
            Err(_elapsed) => Err(AnnounceError::DeadlineExceeded),
        }
    }

    async fn withdraw(&self, key: &ContentKey) -> Result<Receipt, AnnounceError> {
        // TASK-231 (mped DEEP-gate E-finding): a withdrawal ALSO emits a signed record naming
        // `key` + this node to the public DHT, so "LAN-share emits ZERO records to the public
        // DHT" (PRD 102/120/624) is violated if a caller can withdraw an ARBITRARY key. Enforce
        // the self-serve invariant the module doc already CLAIMS ("only ever withdraws records
        // it itself announced"): refuse a key absent from the per-key `announced` floor - the
        // set of keys THIS node announced (re-seeded from disk on a durable restart). `announce`
        // records the key into that floor (save-before-publish) only AFTER passing the
        // eligibility consult above, so a refused announce leaves no key to later withdraw. This
        // needs no allowlist at withdraw time: you can only retract what you (eligibly)
        // published.
        if !self.floor.contains(key) {
            return Err(AnnounceError::Rejected(format!(
                "refusing to withdraw {key}: this node never announced it (self-serve v1 \
                 retracts only its own records; a tombstone for an unannounced key would emit an \
                 unauthorized record to the DHT)"
            )));
        }

        // TASK-231 FIX B (codex NO-GO, cross-mode withdraw): the `announced` floor carries NO
        // authority provenance - it is re-seeded from disk at construction - so a key persisted
        // under a permissive (LAN AdmitAll) mode survives a restart into PUBLIC allowlist mode and
        // would emit an UNALLOWLISTED tombstone (a signed record naming `key` + this node) onto
        // the public DHT, violating "LAN-share emits ZERO records to the public DHT" (PRD
        // 102/120/624). So consult the CURRENT eligibility authority FAIL-CLOSED, on a probe
        // record carrying `key` (the allowlist authority keys on the derived ContentKey), BEFORE
        // the exposure ledger write and any `put_record`/`stop_providing`. A legitimately
        // allowlisted key still withdraws (admit passes); a de-allowlisted key can no longer be
        // ACTIVELY retracted on the public DHT - correct: it expires via its own TTL, and a public
        // node emits ZERO unallowlisted records, tombstones included. Removing this consult is the
        // mutation the cross-mode withdraw bite catches.
        let probe = ProviderRecord {
            key: *key,
            content: Blake3Digest::from_bytes([0u8; 32]),
            provider: self.node_id,
            offers: Vec::new(),
            sequence: 0,
            issued_at: 0,
            expiry: 0,
            signature: [0u8; 64],
        };
        self.eligibility
            .admit(&probe)
            .map_err(AnnounceError::Ineligible)?;

        // Stop local re-advertisement before waiting for persistence or
        // remote quorum. The local operation discloses nothing and cannot
        // be left pending behind a timed-out network write. The signed
        // tombstone still requires a durable sequence before publication.
        self.handle.stop_providing(provider_index_key(key)).await;
        let now = crate::unix_now();
        let withdrawal = self
            .mint_withdrawal(key, now)
            .ok_or_else(|| AnnounceError::Rejected("sequence counter exhausted".to_string()))?;
        let value = encode_provider_withdrawal(&withdrawal)
            .map_err(|e| AnnounceError::Rejected(e.to_string()))?;
        // The tombstone should live at least as long as the record it retracts could
        // remain cached; its own `expiry` bounds that, so hand the store the same instant.
        let expires =
            Some(Instant::now() + Duration::from_secs(withdrawal.expiry.saturating_sub(now)));

        // Save-before-publish on withdraw, symmetric with announce: advance and durably
        // persist the tombstone sequence BEFORE publishing `put_record`. Publishing before
        // saving would allow a crash after publish to reload the pre-withdrawal sequence N
        // and re-allocate N+1 for a new positive announce, splitting consumers that observed
        // the N+1 tombstone from fresh consumers.
        self.floor
            .save_before_publish(*key, withdrawal.sequence, withdrawal.expiry)
            .await?;

        self.ledger.record_all([
            Exposure::new(Recipient::DhtNode, Disclosed::ContentKey),
            Exposure::new(Recipient::DhtNode, Disclosed::OurNodeId),
        ]);

        let value_key = provider_value_key(key, &self.peer_id);
        self.handle
            .put_record(value_key, value, expires)
            .await
            .map_err(AnnounceError::Unreachable)?;
        Ok(Receipt::new("libp2p-kad-withdraw"))
    }

    fn declared_exposure(&self) -> ExposureSurface {
        ExposureSurface::from_exposures([
            Exposure::new(Recipient::DhtNode, Disclosed::ContentKey),
            Exposure::new(Recipient::DhtNode, Disclosed::OurNodeId),
            Exposure::new(Recipient::DhtNode, Disclosed::OurAddress),
            Exposure::new(Recipient::Bootstrap, Disclosed::OurNodeId),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peer_fabric::{ApplyOutcome, ProviderRecordSet, decode_provider_assertion};

    fn key(seed: u8) -> ContentKey {
        ContentKey::from_bytes([seed; 32])
    }
    fn signer(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    #[test]
    fn minted_withdrawal_supersedes_the_last_announced_record() {
        // BITE for AC#1's sequence rule: a withdrawal minted AFTER announcing seq 5 must
        // land as a strictly-newer tombstone (seq 6) that the frozen record_store applies
        // as Withdrawn. If mint used a sequence <= the record's, the store would
        // RejectStale and the record would never be retracted.
        let sk = signer(7);
        let k = key(1);
        let now = 1_000;
        let last = Some(LastPublished {
            sequence: 5,
            expiry: now + 10_000,
        });
        let withdrawal = mint_withdrawal(&sk, &k, last, now).expect("sequence below u64::MAX");
        assert_eq!(withdrawal.sequence, 6, "strictly newer than the record");
        assert!(
            withdrawal.expiry >= now + 10_000,
            "tombstone outlives the record it retracts"
        );
        assert_eq!(
            withdrawal.provider,
            NodeId::from_bytes(sk.verifying_key().to_bytes()),
            "the minted tombstone names the signer"
        );

        // It decodes (self-verifying) and applies as a fresh tombstone.
        let bytes = encode_provider_withdrawal(&withdrawal).unwrap();
        let assertion = decode_provider_assertion(&bytes, &k, now).expect("valid withdrawal");
        let mut set = ProviderRecordSet::new();
        assert_eq!(set.apply(&assertion, now), ApplyOutcome::Withdrawn);
    }

    #[test]
    fn minted_withdrawal_for_unknown_key_is_fresh_and_not_expired() {
        // A withdrawal for a key never announced still yields a valid, non-expired
        // tombstone (sequence 1, expiry now + floor TTL) - so a stale cache held elsewhere
        // can still be retracted. BITE: if expiry were left at 0 it would decode as Stale
        // and never propagate.
        let sk = signer(8);
        let k = key(2);
        let now = 5_000;
        let withdrawal = mint_withdrawal(&sk, &k, None, now).expect("initial withdrawal sequence");
        assert_eq!(withdrawal.sequence, 1);
        assert_eq!(withdrawal.expiry, now + MIN_TOMBSTONE_TTL_SECS);
        let bytes = encode_provider_withdrawal(&withdrawal).unwrap();
        assert!(
            decode_provider_assertion(&bytes, &k, now).is_ok(),
            "a minted tombstone must be fresh and self-verifying"
        );
    }

    #[test]
    fn sequence_exhaustion_at_u64_max_fails_closed_without_wrapping() {
        let sk = signer(10);
        let k = key(4);
        let exhausted = Some(LastPublished {
            sequence: u64::MAX,
            expiry: 10_000,
        });
        assert!(
            mint_withdrawal(&sk, &k, exhausted, 1_000).is_none(),
            "mint_withdrawal at u64::MAX must return None rather than wrap"
        );
        let floor = DurableSeqFloor::empty();
        floor.advance(&k, u64::MAX, 10_000).unwrap();
        assert_eq!(floor.checked_next_sequence(&k), None);
        assert_eq!(floor.next_sequence(&k), u64::MAX);
    }

    fn sequence_key(index: usize) -> ContentKey {
        ContentKey::from_bytes(*blake3::hash(&index.to_le_bytes()).as_bytes())
    }

    #[tokio::test]
    async fn perf17_warm_publication_bytes_grow_linearly() {
        async fn renewal_bytes(n: usize) -> usize {
            use crate::persist;
            let dir = std::env::temp_dir().join(format!("perf17-{}", PeerId::random()));
            let lock = Arc::new(persist::StateDirLock::acquire(&dir).unwrap());
            let path = dir.join(crate::ANNOUNCE_SEQ_FILENAME);
            let now = crate::unix_now();
            let entries: Vec<_> = (0..n).map(|i| (sequence_key(i), 7, now + 600)).collect();
            persist::save_seqs_checked(&path, &entries).unwrap();
            let floor = Arc::new(DurableSeqFloor::from_disk(path.clone(), lock, n).unwrap());
            persist::start_counting_writes(&path);
            for i in 0..n {
                floor
                    .save_before_publish(sequence_key(i), 8, now + 900)
                    .await
                    .unwrap();
                // Every return authorizes publication. A crash here must
                // preserve all renewed and all still-pending counters.
                let disk = persist::load_seqs_checked(&path, now, n).unwrap();
                assert_eq!(disk.len(), n);
                for j in 0..n {
                    let (seq, ttl) = if j <= i { (8, 900) } else { (7, 600) };
                    assert!(disk.contains(&(sequence_key(j), seq, now + ttl)));
                }
            }
            let bytes = persist::finish_counting_writes(&path);
            drop(floor);
            std::fs::remove_dir_all(dir).unwrap();
            assert!(bytes > 0, "renewal wrote no measured sequence bytes");
            bytes
        }

        let small = renewal_bytes(16).await;
        let large = renewal_bytes(32).await;
        assert!(
            large * 2 <= small * 5,
            "durable renewal wrote {small} bytes for 16 keys and {large} bytes for 32 keys"
        );
    }

    #[test]
    fn perf17_compaction_keeps_both_maxima_and_discards_expired_epochs() {
        use crate::persist;
        let dir = std::env::temp_dir().join(format!("sequence-compact-{}", PeerId::random()));
        let lock = Arc::new(persist::StateDirLock::acquire(&dir).unwrap());
        let path = dir.join(crate::ANNOUNCE_SEQ_FILENAME);
        let now = crate::unix_now();
        let k = key(3);
        persist::save_seqs_checked(&path, &[(k, 50, now - 1)]).unwrap();
        let floor = DurableSeqFloor::from_disk(path.clone(), lock, 2).unwrap();
        for seq in 1..=10 {
            floor.advance(&k, seq, now + 900 - seq).unwrap();
            floor.persist_checked(k).unwrap();
            assert_eq!(
                persist::load_seqs_checked(&path, now, 2).unwrap(),
                vec![(k, seq, now + 899)]
            );
            assert!(std::fs::read_to_string(&path).unwrap().lines().count() <= 4);
        }
        // Reclaim a slot without restarting, then start a new sequence for it.
        let old = key(4);
        floor.advance(&old, 30, now - 1).unwrap();
        floor.persist_checked(old).unwrap();
        floor.advance(&key(5), 1, now - 1).unwrap();
        floor.advance(&old, 1, now + 600).unwrap();
        floor.persist_checked(old).unwrap();
        assert!(
            persist::load_seqs_checked(&path, now, 2)
                .unwrap()
                .contains(&(old, 1, now + 600))
        );
        drop(floor);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn perf17_torn_tail_and_replaced_path_block_future_publication() {
        use crate::persist;
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("sequence-tail-{}", PeerId::random()));
        let lock = Arc::new(persist::StateDirLock::acquire(&dir).unwrap());
        let path = dir.join(crate::ANNOUNCE_SEQ_FILENAME);
        let now = crate::unix_now();
        let k = key(1);
        persist::save_seqs_checked(&path, &[(k, 1, now + 600)]).unwrap();
        let floor = DurableSeqFloor::from_disk(path.clone(), lock.clone(), 2).unwrap();
        floor.persist_checked(k).unwrap();
        let moved = dir.join("other");
        std::fs::rename(&path, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &path).unwrap();
        let original = std::fs::read(&moved).unwrap();
        assert!(floor.persist_checked(k).is_err());
        assert_eq!(std::fs::read(&moved).unwrap(), original);
        std::fs::remove_file(&path).unwrap();
        std::fs::rename(moved, &path).unwrap();
        assert!(floor.persist_checked(k).is_err(), "failed writer resumed");
        drop(floor);
        // Missing newline after a truncated expiry still leaves a parseable integer.
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        write!(file, "{} 2 123", "01".repeat(32)).unwrap();
        drop(file);
        assert!(DurableSeqFloor::from_disk(path, lock, 2).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn security_sec42_startup_refuses_overfull_sidecar_and_restores_all_guards() {
        use crate::floor_store::DEFAULT_STORE_CAP as CAP;
        use crate::persist::{StateDirLock, save_seqs_checked};
        let dir = std::env::temp_dir().join(format!("sequence-startup-{}", PeerId::random()));
        let lock = Arc::new(StateDirLock::acquire(&dir).unwrap());
        let path = dir.join(crate::ANNOUNCE_SEQ_FILENAME);
        let until = crate::unix_now() + 600;
        let mut entries: Vec<_> = (0..=CAP).map(|i| (sequence_key(i), 7, until)).collect();
        save_seqs_checked(&path, &entries).unwrap();
        assert!(DurableSeqFloor::from_disk(path.clone(), lock.clone(), CAP).is_err());
        entries[CAP].2 = 0;
        save_seqs_checked(&path, &entries).unwrap();
        let floor = DurableSeqFloor::from_disk(path, lock, CAP).unwrap();
        assert_eq!(floor.snapshot().len(), CAP);
        for i in 0..CAP {
            assert_eq!(floor.next_sequence(&sequence_key(i)), 8);
        }
        drop(floor);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn perf16_lan_sequence_capacity_matches_large_path_budget() {
        let dir = std::env::temp_dir().join(format!("large-lan-{}", PeerId::random()));
        std::fs::create_dir(&dir).unwrap();
        crate::init_empty_floor_sidecars(&dir).unwrap();
        crate::write_state_initialized_marker(&dir).unwrap();
        let until = crate::unix_now() + 600;
        let entries: Vec<_> = (0..4097).map(|i| (sequence_key(i), 7, until)).collect();
        crate::persist::save_seqs_checked(&dir.join(crate::ANNOUNCE_SEQ_FILENAME), &entries)
            .unwrap();
        let config = crate::NodeConfig::new([83; 32])
            .with_lan_confinement(true)
            .with_lan_publication_budget(4097);
        let result = crate::Libp2pFabric::start_durable(config, dir.clone());
        std::fs::remove_dir_all(dir).unwrap();
        let fabric = result.expect("large LAN budget must survive restart");
        for (key, _, _) in entries {
            assert_eq!(fabric.next_announce_sequence(&key), 8);
        }
    }

    #[tokio::test]
    async fn security_sec45_withdrawal_quorum_failure_stops_local_advertising() {
        use crate::swarm::{Node, NodeConfig};
        let node = Node::start(NodeConfig::new([7; 32]).with_kad_server(true)).unwrap();
        let announcer = Libp2pAvailabilityAnnouncer::new(
            node.handle.clone(),
            Arc::new(ExposureLedger::new()),
            node.node_id,
            node.peer_id,
            signer(7),
            Arc::new(peer_fabric::AdmitAllPublication),
        );
        let k = key(3);
        let index = provider_index_key(&k);
        announcer
            .floor
            .advance(&k, 2, crate::unix_now() + 600)
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            // No other peers exist. Local start_providing registers even
            // when the network cannot replicate the advertisement.
            let _ = node.handle.start_providing(index.clone()).await;
            let local = || async {
                node.handle
                    .get_providers(index.clone(), 1)
                    .await
                    .unwrap()
                    .providers
                    .contains(&node.peer_id)
            };
            assert!(local().await);
            let result = announcer.withdraw(&k).await;
            assert!(matches!(result, Err(AnnounceError::Unreachable(_))));
            assert_eq!(announcer.floor.next_sequence(&k), 4);
            assert!(
                !local().await,
                "failed tombstone quorum left a permanent local advertisement"
            );
            let _ = node.handle.start_providing(index.clone()).await;
            assert!(local().await, "later re-admission must survive");
        })
        .await
        .expect("bounded isolated withdrawal");
    }

    #[test]
    fn security_sec42_live_sequence_overflow_preserves_every_guard() {
        use crate::floor_store::DEFAULT_STORE_CAP as CAP;
        let floor = DurableSeqFloor::empty();
        let until = crate::unix_now() + 600;
        for i in 0..CAP {
            floor.advance(&sequence_key(i), 7, until).unwrap();
        }
        floor.advance(&sequence_key(0), 8, until + 1).unwrap();
        assert!(floor.advance(&sequence_key(CAP), 1, until + 2).is_err());
        assert_eq!(floor.snapshot().len(), CAP);
        assert!(!floor.contains(&sequence_key(CAP)));
        assert_eq!(floor.next_sequence(&sequence_key(0)), 9);
        for i in 1..CAP {
            assert_eq!(floor.next_sequence(&sequence_key(i)), 8);
        }
    }

    #[test]
    fn security_sec42_sequence_churn_reclaims_only_expired_slots() {
        use crate::floor_store::DEFAULT_STORE_CAP as CAP;
        let floor = DurableSeqFloor::empty();
        let now = crate::unix_now();
        floor.advance(&sequence_key(0), 7, now + 600).unwrap();
        floor.advance(&sequence_key(0), 8, now - 1).unwrap();
        for i in 1..CAP {
            floor.advance(&sequence_key(i), 1, now - 1).unwrap();
        }
        floor.advance(&sequence_key(CAP), 1, now + 600).unwrap();
        assert_eq!(floor.next_sequence(&sequence_key(0)), 9);
        assert!(floor.contains(&sequence_key(CAP)));
        assert!(floor.snapshot().len() <= CAP);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn perf14_blocked_sequence_writer_allows_heartbeat_before_publish() {
        use crate::swarm::{Node, NodeConfig};
        let node = Node::start(NodeConfig::new([7; 32])).unwrap();
        let parent = std::env::temp_dir().join(format!("perf14-{}", PeerId::random()));
        let announcer = Arc::new(Libp2pAvailabilityAnnouncer::build(
            node.handle.clone(),
            Arc::new(ExposureLedger::new()),
            node.node_id,
            node.peer_id,
            signer(7),
            Arc::new(peer_fabric::AdmitAllPublication),
            DurableSeqFloor {
                seq_path: Some(parent.join("seq")),
                ..DurableSeqFloor::empty()
            },
        ));
        let k = key(3);
        announcer
            .floor
            .advance(&k, 2, crate::unix_now() + 600)
            .unwrap();
        // A regular file in place of the parent forces the eventual write to fail.
        std::fs::File::create_new(&parent).unwrap();
        let (ready, locked) = tokio::sync::oneshot::channel();
        let (heartbeat, release) = std::sync::mpsc::channel();
        let other = Arc::clone(&announcer);
        let writer = std::thread::spawn(move || {
            let _guard = other.floor.persist_lock.lock().unwrap();
            ready.send(()).unwrap();
            // Watchdog releases a synchronously blocked executor on the red path.
            release.recv_timeout(Duration::from_secs(2)).is_ok()
        });
        locked.await.unwrap();
        // Poll the real withdrawal first. It must yield before taking the
        // contended writer lock so the same runtime can release the writer.
        let (result, _) = tokio::join!(biased; announcer.withdraw(&k), async {
            let _ = heartbeat.send(());
        });
        let responsive = writer.join().unwrap();
        std::fs::remove_file(parent).unwrap();
        assert!(matches!(result, Err(AnnounceError::Persist(_))));
        assert!(
            announcer.ledger.is_empty(),
            "failed save disclosed a withdrawal"
        );
        assert!(responsive, "sequence persistence blocked the Tokio worker");
    }

    #[test]
    fn security_sec07_shorter_refresh_retains_the_provider_sequence_guard() {
        let floor = DurableSeqFloor::empty();
        let k = key(3);
        floor.advance(&k, 40, 600).unwrap();
        floor.advance(&k, 41, 60).unwrap();
        let live = crate::persist::sweep_and_cap_seqs(floor.snapshot(), 90, 4).unwrap();
        assert_eq!(live, vec![(k, 41, 600)]);
    }

    proptest::proptest! {
        #[test]
        fn prop_sequence_and_expiry_guards_are_order_independent(
            events in proptest::collection::vec((1u64..=u64::MAX, 1u64..=MAX_RECORD_TTL_SECS), 1..32)
        ) {
            let floor = DurableSeqFloor::empty();
            let k = key(3);
            for &(seq, expiry) in &events {
                floor.advance(&k, seq, expiry).unwrap();
            }
            let highest = events.iter().map(|e| e.0).max().unwrap();
            let longest = events.iter().map(|e| e.1).max().unwrap();
            proptest::prop_assert_eq!(floor.snapshot(), vec![(k, highest, longest)]);
        }
    }

    #[test]
    fn a_post_restart_tombstone_outlives_any_capped_record() {
        // TASK-176 #2 BITE: the WORST case for resurrection is a post-restart withdrawal
        // (`last` unknown -> the tombstone gets only the floor TTL) racing a record
        // published at the MAXIMUM allowed TTL just before `now`. The tombstone must still
        // outlive it. Because MIN_TOMBSTONE_TTL_SECS == MAX_RECORD_TTL_SECS, it does.
        // Mutation: drop MIN_TOMBSTONE_TTL_SECS below MAX_RECORD_TTL_SECS and this fails
        // (and the compile-time `const _` pin refuses to build) - the invariant bites two
        // ways.
        let sk = signer(9);
        let k = key(3);
        let now = 1_000_000;
        // A max-TTL record published at t0 <= now: its expiry is at most t0 + cap <= now + cap.
        let worst_case_record_expiry = now + MAX_RECORD_TTL_SECS;
        let tombstone =
            mint_withdrawal(&sk, &k, None, now).expect("post-restart withdrawal sequence"); // post-restart: last unknown
        assert!(
            tombstone.expiry >= worst_case_record_expiry,
            "a post-restart tombstone (expiry {}) must outlive a max-TTL record \
             (expiry {})",
            tombstone.expiry,
            worst_case_record_expiry
        );
        // (The MIN_TOMBSTONE_TTL_SECS >= MAX_RECORD_TTL_SECS invariant itself is pinned at
        // COMPILE TIME by the `const _` assertion above, so it is not restated here as a
        // runtime const-assert.)
    }

    /// TASK-285 HIGH-1 BITE: two concurrent savers advancing DIFFERENT keys must BOTH survive on
    /// disk. The persist path holds `persist_lock` across snapshot AND write, so a second saver
    /// cannot snapshot-and-rename inside the first's window and clobber it. This is DETERMINISTIC:
    /// saver A pauses (a test-only hook) after snapshotting {k1} but before writing, WHILE HOLDING
    /// the persist lock; saver B advances k2 and persists in that window. Serialized, B blocks on
    /// the lock and appends k2 to the checkpoint containing k1. Removing the
    /// `persist_lock` acquisition in `persist_checked_hooked` (the mutation) lets B write during A's
    /// pause and A's stale {k1} snapshot renames LAST, DROPPING k2's durable advance -> RED (the
    /// restart-rollback hazard the floor exists to prevent).
    #[test]
    fn concurrent_persist_never_drops_a_key_floor() {
        use std::sync::mpsc;
        use std::thread;
        use std::time::Duration;

        let path = std::env::temp_dir().join(format!(
            "nix-p2p-high1-{}-{:?}.txt",
            std::process::id(),
            thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);

        let floor = Arc::new(DurableSeqFloor {
            seq_path: Some(path.clone()),
            ..DurableSeqFloor::empty()
        });
        let k1 = key(1);
        let k2 = key(2);
        let now = crate::unix_now();
        floor.advance(&k1, 7, now + 1_000).unwrap();

        // Saver A: persist k1; its hook signals after snapshot, then PAUSES (holding persist_lock in
        // the fixed build) to open the concurrent-write window for B.
        let (snapped_tx, snapped_rx) = mpsc::channel();
        let floor_a = Arc::clone(&floor);
        let a = thread::spawn(move || {
            floor_a
                .persist_checked_hooked(k1, || {
                    let _ = snapped_tx.send(());
                    thread::sleep(Duration::from_millis(400));
                })
                .expect("saver A persist ok");
        });

        // Saver B: once A has snapshotted, advance a DIFFERENT key and persist it.
        snapped_rx.recv().expect("saver A signalled its snapshot");
        floor.advance(&k2, 3, now + 2_000).unwrap();
        floor.persist_checked(k2).expect("saver B persist ok");

        a.join().expect("saver A joined");

        let on_disk = crate::persist::load_seqs_checked(&path, now, 2).unwrap();
        let has_k1 = on_disk.iter().any(|(k, s, _)| *k == k1 && *s == 7);
        let has_k2 = on_disk.iter().any(|(k, s, _)| *k == k2 && *s == 3);
        let _ = std::fs::remove_file(&path);
        assert!(
            has_k1 && has_k2,
            "both concurrently-advanced key floors must survive on disk (snapshot+write serialized); \
             got k1={has_k1} k2={has_k2}, disk={on_disk:?}"
        );
    }
}
