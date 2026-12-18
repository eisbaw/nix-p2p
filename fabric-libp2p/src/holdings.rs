//! LAN holdings exchange (TASK-335): inside the trusted, LAN-confined lan-share pool each
//! node pushes the set of paths it can serve right now, then deltas, so "which live LAN
//! peer holds X?" is a local memory probe instead of a network round trip per narinfo.
//!
//! Owner decision: a holdings list is allowed ONLY between LAN-confined lan-share nodes.
//! The protocol is never installed without LAN confinement (public-share keeps the
//! no-enumeration rule: kad yes/no per key, no list), and an accepted push is authorised
//! by its actual LAN connection, like the LAN metadata protocol.
//!
//! A set holds 64-bit fingerprints of two item kinds: the store hash (narinfo lookups,
//! keyed by store path) and the signed NarHash (the raw-serve decision, keyed by content).
//! Two encodings sit behind [`HoldingsSet`] so they can be compared:
//!   * [`HoldingsEncoding::Exact`]: sorted fingerprints, 8 bytes per item; a false
//!     positive needs a 64-bit collision.
//!   * [`HoldingsEncoding::Bloom`]: a Bloom filter at [`BLOOM_BITS_PER_ITEM`] bits and
//!     [`BLOOM_HASHES`] probes per item, about 1% false positives; removals are not
//!     applied (a stale bit is one more false positive) until the next full snapshot.
//!
//! A third set, `custom`, holds the store fingerprints of held paths that carry no
//! upstream signature (local or LAN-only builds, TASK-341): a consumer may ask the upstream
//! at once for a held path NOT in it, and never for one in it. A Bloom false positive
//! there only treats a public path as custom (the safe side).
//!
//! The `store` set is the FULL store index, not just the admitted paths: every
//! `/nix/store` entry name the sender's index knows, admitted or not (the store hash is
//! the 32-char filename prefix, so the fingerprint needs only the name). Together with
//! `store_quiet` (below) this makes a "not held" trustworthy for ABSENCE, which is what
//! lets a consumer answer a delegated 404 without asking anyone.
//!
//! `store_quiet`: the sender's `/nix/store` was UNCHANGED (one stat per push tick) since
//! the scan the pushed `store` set reflects, so the set names every entry that exists
//! right now. A quiet "not held" is provable absence: the sender's own rescan would stat
//! the same unchanged store and find the same names. A not-quiet store (a build or fetch
//! changed it <200 ms ago - the next push tick has not reported the change yet) keeps
//! the consumer asking, the pre-store_quiet fallback. The bit travels on every message
//! (a flip with an unchanged set is pushed as an empty delta, and the 10 s keepalive
//! carries it too), so a receiver holds the sender's current freshness within one push
//! tick.
//!
//! Correctness never rests on the set: a positive only selects which peer to ask. The
//! narinfo is still LAN-signature verified, the NAR still Bao-verified against the peer's
//! signed provider record, and a "not held" answer or a failed fetch falls back upstream.
//!
//! The receiver bounds what it retains: one peer's stored sets stay under
//! [`MAX_HOLDINGS_BYTES_PER_PEER`] and all peers' together under
//! [`MAX_HOLDINGS_BYTES_TOTAL`]. A push whose stored result would pass a ceiling is
//! refused whole — nothing is applied and the ack is 0 — so a peer cannot grow the
//! receiver's memory without limit; an honest sender answered 0 resends a full set.
//!
//! An accepted push that GAINS store fingerprints notifies the [`StoreGainObserver`]
//! the composition root registered, so state derived from "no peer holds X" (the
//! daemon's narinfo negative cache) can be dropped for exactly the gained paths.
//!
//! Wire (big endian), one message per stream, answered by an 8-byte ack:
//!   message := version:u8=3 kind:u8 generation:u64 store_quiet:u8 body
//!   kind 0 (full)  body := set(store) set(nar) set(custom)
//!   kind 1 (delta) body := base:u64 list(store+) list(store-) list(nar+) list(nar-)
//!                          list(custom+) list(custom-)
//!   set  := 0:u8 list                      (exact)
//!         | 1:u8 hashes:u8 words:u32 u64*  (bloom)
//!   list := n:u32 u64*n
//!   ack  := generation:u64 the receiver holds after applying (0: nothing held, or the
//!          push was refused over a retained-set ceiling; send full).
//!
//! Version 3 added `store_quiet`. A version 2 message (no byte, sent by a pre-store_quiet
//! peer over the still-accepted `/lan-holdings/2` stream) decodes with `store_quiet`
//! false, so an old peer's sets are used for positive routing only and never trusted for
//! absence; a version 3 sender gets `Unsupported` from an old receiver and is retried as
//! any peer that does not speak the protocol.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::{AsyncReadExt, AsyncWriteExt, StreamExt};
use libp2p::swarm::ConnectionId;
use libp2p::{PeerId, StreamProtocol};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::swarm::SwarmHandle;

/// Largest holdings message accepted (a full exact set of ~500k items).
pub const MAX_HOLDINGS_MESSAGE: usize = 8 * 1024 * 1024;
/// Largest number of fingerprints in one list or exact set.
const MAX_ITEMS: usize = MAX_HOLDINGS_MESSAGE / 8;
/// Bloom sizing: ~1% false positives at 10 bits and 7 probes per item.
pub const BLOOM_BITS_PER_ITEM: usize = 10;
pub const BLOOM_HASHES: u8 = 7;
/// Most LAN peers retained. A certified full set can displace an unsigned hint.
pub const MAX_HOLDINGS_PEERS: usize = 64;
/// Ceiling on the holdings ONE peer may leave stored, in set-payload bytes. Sized for
/// a desktop store of ~150k servable paths across all three sets: 150k `store` entries
/// x 8 B = 1.2 MB, plus up to 150k admitted `nar` entries (1.2 MB) and up to 150k
/// `custom` entries (1.2 MB) = 3.6 MB Exact (or ~549 KiB Bloom), rounded up to 4 MiB =
/// 524k fingerprints of headroom. A push whose stored result would exceed it is refused
/// whole (nothing applied, ack 0).
pub const MAX_HOLDINGS_BYTES_PER_PEER: usize = 4 * 1024 * 1024;
/// Ceiling on the holdings of ALL peers together: [`MAX_HOLDINGS_BYTES_PER_PEER`] for
/// each of at most [`MAX_HOLDINGS_PEERS`] peers. Unreachable while both of those hold;
/// kept as the belt over them, so the total stays bounded if either is relaxed.
pub const MAX_HOLDINGS_BYTES_TOTAL: usize = MAX_HOLDINGS_BYTES_PER_PEER * MAX_HOLDINGS_PEERS;

const VERSION: u8 = 3;
/// Still accepted on decode only (the pre-store_quiet wire format): an old peer's push
/// decodes with `store_quiet` false and is never trusted for absence.
const LEGACY_VERSION: u8 = 2;
const KIND_FULL: u8 = 0;
const KIND_DELTA: u8 = 1;
const SET_EXACT: u8 = 0;
const SET_BLOOM: u8 = 1;

/// Domain-separated 64-bit fingerprint of one item.
fn fingerprint(domain: u8, item: &[u8]) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&[domain]);
    hasher.update(item);
    let digest = hasher.finalize();
    u64::from_be_bytes(digest.as_bytes()[..8].try_into().expect("8 bytes"))
}

/// Fingerprint of a 32-character nixbase32 store hash.
pub fn store_fingerprint(store_hash: &str) -> u64 {
    fingerprint(b's', store_hash.as_bytes())
}

/// Fingerprint of a signed NarHash (its 32 raw sha256 bytes).
pub fn nar_fingerprint(nar_hash_sha256: &[u8; 32]) -> u64 {
    fingerprint(b'n', nar_hash_sha256)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldingsEncoding {
    Exact,
    Bloom,
}

impl std::str::FromStr for HoldingsEncoding {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "exact" => Ok(Self::Exact),
            "bloom" => Ok(Self::Bloom),
            other => Err(format!(
                "unknown LAN holdings encoding {other:?} (exact|bloom)"
            )),
        }
    }
}

/// One peer's set of fingerprints, in either encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldingsSet {
    /// Sorted, deduplicated.
    Exact(Vec<u64>),
    Bloom {
        hashes: u8,
        words: Vec<u64>,
    },
}

/// Compute the number of 64-bit words required for a Bloom filter holding `item_count` items,
/// returning `None` if either the bit count or byte size would overflow.
fn bloom_word_count(item_count: usize) -> Option<usize> {
    let bits = item_count.checked_mul(BLOOM_BITS_PER_ITEM)?.max(64);
    let words = bits.div_ceil(64);
    words.checked_mul(8)?;
    u64::try_from(words).ok()?.checked_mul(64)?;
    Some(words)
}

/// Compute the `(word_index, bit_mask)` for Bloom probe `probe_index` of `item` in a filter with
/// `word_count` 64-bit words. Returns `None` if `word_count == 0` or `word_count * 64` overflows
/// `u64`, guaranteeing zero divide-by-zero, zero overflow, and in-bounds indexing.
fn bloom_bit_location(item: u64, probe_index: u8, word_count: usize) -> Option<(usize, u64)> {
    if word_count == 0 {
        return None;
    }
    let bits = u64::try_from(word_count).ok()?.checked_mul(64)?;
    let step = item.rotate_left(32) | 1;
    let bit = item.wrapping_add(u64::from(probe_index).wrapping_mul(step)) % bits;
    let word_index = usize::try_from(bit / 64).ok()?;
    let bit_mask = 1u64 << (bit % 64);
    Some((word_index, bit_mask))
}

/// Check whether a raw wire holdings message fits within [`MAX_HOLDINGS_MESSAGE`].
fn holdings_message_within_limit(message_len: usize) -> bool {
    message_len <= MAX_HOLDINGS_MESSAGE
}

/// Checked payload bytes for a single holdings set of `len` `u64` entries.
fn holdings_set_bytes_checked(len: usize) -> Option<usize> {
    len.checked_mul(8)
}

/// Checked payload bytes across a peer's three holdings sets (`store`, `nar`, `custom`).
fn holdings_peer_bytes_checked(
    store_len: usize,
    nar_len: usize,
    custom_len: usize,
) -> Option<usize> {
    let store = holdings_set_bytes_checked(store_len)?;
    let nar = holdings_set_bytes_checked(nar_len)?;
    let custom = holdings_set_bytes_checked(custom_len)?;
    store.checked_add(nar)?.checked_add(custom)
}

/// Check whether retaining `peer_bytes` alongside `other_peers_bytes` stays within both the
/// per-peer and aggregate byte ceilings without overflowing `usize`.
fn holdings_within_ceilings(
    peer_bytes: usize,
    other_peers_bytes: usize,
    per_peer_limit: usize,
    total_limit: usize,
) -> bool {
    peer_bytes <= per_peer_limit
        && other_peers_bytes
            .checked_add(peer_bytes)
            .is_some_and(|total| total <= total_limit)
}

/// Admit a peer's holdings payload iff its three sets' checked byte footprint fits both
/// `per_peer_limit` and `total_limit` alongside `other_peers_bytes`.
fn holdings_budget_admits(
    store_len: usize,
    nar_len: usize,
    custom_len: usize,
    other_peers_bytes: usize,
    per_peer_limit: usize,
    total_limit: usize,
) -> Option<usize> {
    let peer_bytes = holdings_peer_bytes_checked(store_len, nar_len, custom_len)?;
    if holdings_within_ceilings(peer_bytes, other_peers_bytes, per_peer_limit, total_limit) {
        Some(peer_bytes)
    } else {
        None
    }
}

impl HoldingsSet {
    pub fn build(encoding: HoldingsEncoding, items: &BTreeSet<u64>) -> Self {
        match encoding {
            HoldingsEncoding::Exact => Self::Exact(items.iter().copied().collect()),
            HoldingsEncoding::Bloom => {
                let words = bloom_word_count(items.len())
                    .expect("in-memory holdings set exceeds Bloom filter capacity");
                let mut set = Self::Bloom {
                    hashes: BLOOM_HASHES,
                    words: vec![0; words],
                };
                for item in items {
                    set.insert(*item);
                }
                set
            }
        }
    }

    /// Charge all allocated slots, including unused capacity in received vectors.
    fn retained_slots(&self) -> usize {
        match self {
            Self::Exact(items) => items.capacity(),
            Self::Bloom { words, .. } => words.capacity(),
        }
    }

    pub fn contains(&self, item: u64) -> bool {
        match self {
            Self::Exact(items) => items.binary_search(&item).is_ok(),
            Self::Bloom { hashes, words } => (0..*hashes).all(|probe| {
                bloom_bit_location(item, probe, words.len())
                    .is_some_and(|(word_idx, mask)| words[word_idx] & mask != 0)
            }),
        }
    }

    /// Bloom only; exact sets are built sorted and changed by [`Self::merged`].
    fn insert(&mut self, item: u64) {
        if let Self::Bloom { hashes, words } = self {
            let word_count = words.len();
            for probe in 0..*hashes {
                if let Some((word_idx, mask)) = bloom_bit_location(item, probe, word_count) {
                    words[word_idx] |= mask;
                }
            }
        }
    }

    /// Apply a delta. Exact sets merge in one pass (O(n + k log k)); a Bloom filter cannot
    /// forget, so a removed item stays a false positive until the sender's next full set.
    /// Return a staged replacement only for a touched set.
    fn merged(&self, added: &[u64], removed: &[u64]) -> Option<Self> {
        if added.is_empty() && removed.is_empty() {
            return None;
        }
        match self {
            Self::Exact(items) => {
                #[cfg(test)]
                if let Some(pause) = tests::PAUSE_MERGE.take() {
                    pause();
                }
                let removed: BTreeSet<u64> = removed.iter().copied().collect();
                let mut added: Vec<u64> = added.to_vec();
                added.sort_unstable();
                added.dedup();
                let mut merged = Vec::with_capacity(items.len() + added.len());
                let mut new = added.into_iter().peekable();
                for item in items.iter().copied() {
                    while let Some(next) = new.next_if(|n| *n < item) {
                        merged.push(next);
                    }
                    new.next_if_eq(&item);
                    merged.push(item);
                }
                merged.extend(new);
                merged.retain(|item| !removed.contains(item));
                // Scratch space for overlapping additions and removals must not
                // become a permanent charge against the peer's retained budget.
                Some(Self::Exact(merged.into_boxed_slice().into_vec()))
            }
            Self::Bloom { .. } if added.is_empty() => None,
            Self::Bloom { .. } => {
                let mut next = self.clone();
                for item in added {
                    next.insert(*item);
                }
                Some(next)
            }
        }
    }

    /// Bytes held in memory for this set (the payload, not the container overhead).
    pub fn memory_bytes(&self) -> usize {
        self.retained_slots().saturating_mul(8)
    }
}

/// The net change between two generations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HoldingsDelta {
    pub store_added: Vec<u64>,
    pub store_removed: Vec<u64>,
    pub nar_added: Vec<u64>,
    pub nar_removed: Vec<u64>,
    pub custom_added: Vec<u64>,
    pub custom_removed: Vec<u64>,
}

impl HoldingsDelta {
    fn is_empty(&self) -> bool {
        self.store_added.is_empty()
            && self.store_removed.is_empty()
            && self.nar_added.is_empty()
            && self.nar_removed.is_empty()
            && self.custom_added.is_empty()
            && self.custom_removed.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldingsMessage {
    Full {
        generation: u64,
        /// The `store` set reflects an unchanged `/nix/store` (see the module doc).
        store_quiet: bool,
        store: HoldingsSet,
        nar: HoldingsSet,
        custom: HoldingsSet,
    },
    Delta {
        base: u64,
        generation: u64,
        store_quiet: bool,
        delta: HoldingsDelta,
    },
}

fn put_list(out: &mut Vec<u8>, items: &[u64]) {
    out.extend_from_slice(&(items.len() as u32).to_be_bytes());
    for item in items {
        out.extend_from_slice(&item.to_be_bytes());
    }
}

fn put_set(out: &mut Vec<u8>, set: &HoldingsSet) {
    match set {
        HoldingsSet::Exact(items) => {
            out.push(SET_EXACT);
            put_list(out, items);
        }
        HoldingsSet::Bloom { hashes, words } => {
            out.push(SET_BLOOM);
            out.push(*hashes);
            put_list(out, words);
        }
    }
}

impl HoldingsMessage {
    pub fn generation(&self) -> u64 {
        match self {
            Self::Full { generation, .. } | Self::Delta { generation, .. } => *generation,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![VERSION];
        match self {
            Self::Full {
                generation,
                store_quiet,
                store,
                nar,
                custom,
            } => {
                out.push(KIND_FULL);
                out.extend_from_slice(&generation.to_be_bytes());
                out.push(u8::from(*store_quiet));
                put_set(&mut out, store);
                put_set(&mut out, nar);
                put_set(&mut out, custom);
            }
            Self::Delta {
                base,
                generation,
                store_quiet,
                delta,
            } => {
                out.push(KIND_DELTA);
                out.extend_from_slice(&generation.to_be_bytes());
                out.push(u8::from(*store_quiet));
                out.extend_from_slice(&base.to_be_bytes());
                for list in [
                    &delta.store_added,
                    &delta.store_removed,
                    &delta.nar_added,
                    &delta.nar_removed,
                    &delta.custom_added,
                    &delta.custom_removed,
                ] {
                    put_list(&mut out, list);
                }
            }
        }
        out
    }

    /// Strict decode: unknown version (2 is the accepted pre-store_quiet legacy),
    /// unknown kind/set tag, an exact set that is not strictly increasing, a malformed
    /// Bloom filter, or trailing bytes are all rejected. A legacy version 2 message
    /// decodes with `store_quiet` false.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if !holdings_message_within_limit(bytes.len()) {
            return Err("holdings message too large".into());
        }
        let mut reader = Reader { bytes, at: 0 };
        let version = reader.u8()?;
        if version != VERSION && version != LEGACY_VERSION {
            return Err("unknown holdings version".into());
        }
        let kind = reader.u8()?;
        let generation = reader.u64()?;
        if generation == 0 {
            return Err("holdings generation 0 is reserved".into());
        }
        let store_quiet = version == VERSION && reader.u8()? != 0;
        let message = match kind {
            KIND_FULL => Self::Full {
                generation,
                store_quiet,
                store: reader.set()?,
                nar: reader.set()?,
                custom: reader.set()?,
            },
            KIND_DELTA => {
                let base = reader.u64()?;
                let delta = HoldingsDelta {
                    store_added: reader.list()?,
                    store_removed: reader.list()?,
                    nar_added: reader.list()?,
                    nar_removed: reader.list()?,
                    custom_added: reader.list()?,
                    custom_removed: reader.list()?,
                };
                // base == generation is the empty "are we in sync?" probe.
                if base > generation || (base == generation && !delta.is_empty()) {
                    return Err("holdings delta does not move forward".into());
                }
                Self::Delta {
                    base,
                    generation,
                    store_quiet,
                    delta,
                }
            }
            _ => return Err("unknown holdings message kind".into()),
        };
        if reader.at != bytes.len() {
            return Err("trailing bytes after holdings message".into());
        }
        Ok(message)
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let end = self
            .at
            .checked_add(n)
            .filter(|end| *end <= self.bytes.len())
            .ok_or("truncated holdings message")?;
        let out = &self.bytes[self.at..end];
        self.at = end;
        Ok(out)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().expect("4")))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().expect("8")))
    }
    fn list(&mut self) -> Result<Vec<u64>, String> {
        let n = self.u32()? as usize;
        if n > MAX_ITEMS {
            return Err("holdings list too long".into());
        }
        if n > (self.bytes.len() - self.at) / size_of::<u64>() {
            return Err("truncated holdings list".into());
        }
        let mut items = Vec::with_capacity(n);
        for _ in 0..n {
            items.push(self.u64()?);
        }
        Ok(items)
    }
    fn set(&mut self) -> Result<HoldingsSet, String> {
        match self.u8()? {
            SET_EXACT => {
                let items = self.list()?;
                if items.windows(2).any(|w| w[0] >= w[1]) {
                    return Err("exact holdings set not strictly sorted".into());
                }
                Ok(HoldingsSet::Exact(items))
            }
            SET_BLOOM => {
                let hashes = self.u8()?;
                let words = self.list()?;
                if hashes == 0 || hashes > 32 || words.is_empty() {
                    return Err("malformed Bloom holdings filter".into());
                }
                Ok(HoldingsSet::Bloom { hashes, words })
            }
            _ => Err("unknown holdings set encoding".into()),
        }
    }
}

/// A LAN key delegates custom classification only to the authenticated
/// libp2p identity in this stream. No Nix fingerprint can sign this domain.
pub fn holdings_certificate_message(peer: PeerId) -> Vec<u8> {
    [b"nix-p2p/holdings/peer/v1\0".as_slice(), &peer.to_bytes()].concat()
}

fn certified(peer: PeerId, proof: &[u8; 96], trusted: &[[u8; 32]]) -> bool {
    let key: &[u8; 32] = proof[..32].try_into().unwrap();
    if !trusted.contains(key) {
        return false;
    }
    let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(key) else {
        return false;
    };
    let signature = ed25519_dalek::Signature::from_bytes(proof[32..].try_into().unwrap());
    key.verify_strict(&holdings_certificate_message(peer), &signature)
        .is_ok()
}

/// What one remote peer told us it holds.
#[derive(Debug, Clone)]
struct PeerState {
    authenticated: bool,
    generation: u64,
    /// The sender's store was unchanged since the scan its pushed store set reflects.
    store_quiet: bool,
    store: Arc<HoldingsSet>,
    nar: Arc<HoldingsSet>,
    custom: Arc<HoldingsSet>,
}

impl PeerState {
    /// Payload bytes retained for this peer (all three sets).
    fn bytes(&self) -> usize {
        holdings_peer_bytes_checked(
            self.store.retained_slots(),
            self.nar.retained_slots(),
            self.custom.retained_slots(),
        )
        .unwrap_or(usize::MAX)
    }
}

/// Consumer side: the latest holdings of every LAN peer that pushed one. Callers combine
/// it with liveness and connection state; this only answers set membership.
pub struct PeerHoldings {
    peers: Mutex<HashMap<PeerId, Arc<PeerState>>>,
    /// Retained-set ceilings in payload bytes; the shipped defaults are the
    /// [`MAX_HOLDINGS_BYTES_*`] constants.
    per_peer: usize,
    total: usize,
    /// The composition root's [`StoreGainObserver`] (the daemon's narinfo-negative
    /// invalidation bridge); `None` until registered.
    observer: Mutex<Option<Arc<dyn StoreGainObserver>>>,
}

// Manual: the observer is a trait object with no Debug bound.
impl std::fmt::Debug for PeerHoldings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerHoldings").finish_non_exhaustive()
    }
}

impl Default for PeerHoldings {
    fn default() -> Self {
        Self {
            peers: Mutex::new(HashMap::new()),
            per_peer: MAX_HOLDINGS_BYTES_PER_PEER,
            total: MAX_HOLDINGS_BYTES_TOTAL,
            observer: Mutex::new(None),
        }
    }
}

impl PeerHoldings {
    /// A receiver with explicit retained-set ceilings. Shipped nodes use [`Default`];
    /// only the measurement bench probes sizes past the shipped ceiling.
    pub fn with_ceilings(per_peer: usize, total: usize) -> Self {
        Self {
            peers: Mutex::new(HashMap::new()),
            per_peer,
            total,
            observer: Mutex::new(None),
        }
    }

    /// Register the observer notified whenever an accepted push GAINS store
    /// fingerprints. The composition root (the daemon binary) wires its
    /// narinfo-negative invalidation here; the fabric itself holds no cache to
    /// invalidate. Registering replaces any earlier observer.
    pub fn set_store_gain_observer(&self, observer: Arc<dyn StoreGainObserver>) {
        *self.observer.lock().expect("store gain observer poisoned") = Some(observer);
    }

    /// Apply a pushed message from `peer`; returns the generation now held (the ack).
    ///
    /// Refusal rule: a message is applied whole or not at all. If its stored result would
    /// exceed a retained-set ceiling — this peer's sets, or every peer's together —
    /// nothing is applied and the ack is 0, the sender's existing "resend a full set"
    /// signal, so the receiver is never left with a half-applied delta. The receiver
    /// keeps the peer's last accepted set; a sender whose full set is itself over the
    /// ceiling is refused again on every push, at one bounded message per push.
    pub fn apply(&self, peer: PeerId, message: HoldingsMessage) -> u64 {
        self.apply_inner(peer, message, false)
    }

    /// The caller obtains peer from the authenticated stream, never the payload.
    pub fn apply_certified(
        &self,
        peer: PeerId,
        message: HoldingsMessage,
        proof: &[u8; 96],
        trusted: &[[u8; 32]],
    ) -> u64 {
        if !certified(peer, proof, trusted) {
            return 0;
        }
        self.apply_inner(peer, message, true)
    }

    fn apply_inner(&self, peer: PeerId, message: HoldingsMessage, authenticated: bool) -> u64 {
        // A wire-sized merge, sort or diff can be expensive. Readers include
        // synchronous privacy checks on async workers, so take a cheap immutable
        // snapshot here and validate its identity again when committing.
        let previous = {
            let peers = self.peers.lock().expect("peer holdings poisoned");
            let current = peers.get(&peer);
            if (current.is_none() && peers.len() >= MAX_HOLDINGS_PEERS && !authenticated)
                || current.is_some_and(|s| s.authenticated && !authenticated)
            {
                return 0;
            }
            current.cloned()
        };
        // Reject oversize sets before computing gains. Aggregate capacity
        // depends on concurrent updates and must be checked at commit.
        let fits = |store: &HoldingsSet, nar: &HoldingsSet, custom: &HoldingsSet, others| {
            holdings_budget_admits(
                store.retained_slots(),
                nar.retained_slots(),
                custom.retained_slots(),
                others,
                self.per_peer,
                self.total,
            )
            .is_some()
        };
        let (next, gained) = match message {
            HoldingsMessage::Full {
                generation,
                store_quiet,
                store,
                nar,
                custom,
            } => {
                if !fits(&store, &nar, &custom, 0) {
                    tracing::warn!(%peer, "holdings refused: over a retained-set ceiling");
                    return 0;
                }
                let gained =
                    gained_by_full(previous.as_ref().map(|old| old.store.as_ref()), &store);
                (
                    PeerState {
                        authenticated,
                        generation,
                        store_quiet,
                        store: Arc::new(store),
                        nar: Arc::new(nar),
                        custom: Arc::new(custom),
                    },
                    gained,
                )
            }
            HoldingsMessage::Delta {
                base,
                generation,
                store_quiet,
                delta,
            } => {
                let Some(state) = previous.as_deref() else {
                    return 0;
                };
                if state.authenticated != authenticated {
                    return 0;
                }
                if state.generation != base {
                    return state.generation;
                }
                // Share untouched sets, including all three for a quiet-only probe.
                let mut next = state.clone();
                next.store_quiet = store_quiet;
                next.generation = generation;
                if base == generation {
                    (next, GainedStore::Items(Vec::new()))
                } else {
                    if let Some(set) = state.store.merged(&delta.store_added, &delta.store_removed)
                    {
                        next.store = Arc::new(set);
                    }
                    if let Some(set) = state.nar.merged(&delta.nar_added, &delta.nar_removed) {
                        next.nar = Arc::new(set);
                    }
                    if let Some(set) = state
                        .custom
                        .merged(&delta.custom_added, &delta.custom_removed)
                    {
                        next.custom = Arc::new(set);
                    }
                    if !fits(&next.store, &next.nar, &next.custom, 0) {
                        tracing::warn!(%peer, "holdings refused: over a retained-set ceiling");
                        return 0;
                    }
                    // Ignore cancellations and existing items on exact sets. Bloom
                    // positives may be collisions, so notify conservatively.
                    let mut gained = delta.store_added;
                    if let HoldingsSet::Exact(old) = state.store.as_ref() {
                        gained.retain(|item| {
                            old.binary_search(item).is_err() && next.store.contains(*item)
                        });
                    }
                    gained.sort_unstable();
                    gained.dedup();
                    (next, GainedStore::Items(gained))
                }
            }
        };
        let ack = next.generation;
        {
            let mut peers = self.peers.lock().expect("peer holdings poisoned");
            let replaced = match (previous.as_ref(), peers.get(&peer)) {
                (Some(old), Some(current)) if Arc::ptr_eq(old, current) => peer,
                (None, None) if peers.len() < MAX_HOLDINGS_PEERS => peer,
                // A new identity can reach commit only with a full snapshot.
                // Preserve trusted privacy signals ahead of unsigned routing
                // hints. Choose the largest hint so a fitting replacement is
                // never refused just because a smaller one was chosen.
                (None, None) if authenticated => {
                    let Some((&victim, _)) = peers
                        .iter()
                        .filter(|(_, state)| !state.authenticated)
                        .max_by_key(|(_, state)| state.bytes())
                    else {
                        return 0;
                    };
                    victim
                }
                // Disconnect or competing push. Never restore an obsolete
                // snapshot or notify for it. Ask the sender to resynchronize.
                _ => return 0,
            };
            let others = peers
                .iter()
                .filter(|(id, _)| *id != &replaced)
                .fold(0usize, |acc, (_, state)| acc.saturating_add(state.bytes()));
            if !fits(&next.store, &next.nar, &next.custom, others) {
                drop(peers);
                tracing::warn!(%peer, "holdings refused: over a retained-set ceiling");
                return 0;
            }
            if replaced != peer {
                peers.remove(&replaced);
            }
            peers.insert(peer, Arc::new(next));
        }
        let observer = self
            .observer
            .lock()
            .expect("store gain observer poisoned")
            .clone();
        if let Some(observer) = observer {
            match gained {
                GainedStore::Items(added) if !added.is_empty() => observer.store_gained(&added),
                GainedStore::Items(_) => {}
                GainedStore::Unknown => observer.store_gained_unknown(),
            }
        }
        ack
    }

    /// The generation held for `peer`, if it ever pushed (an ack for an empty delta).
    pub fn generation(&self, peer: &PeerId) -> Option<u64> {
        let peers = self.peers.lock().expect("peer holdings poisoned");
        peers.get(peer).map(|s| s.generation)
    }

    /// Whether `peer`'s last pushed store set reflects an unchanged `/nix/store`: a
    /// `Some(false)` (the store changed, or a pre-store_quiet legacy push) keeps the
    /// caller asking; `None`: `peer` never pushed holdings.
    pub fn store_quiet(&self, peer: &PeerId) -> Option<bool> {
        let peers = self.peers.lock().expect("peer holdings poisoned");
        peers.get(peer).map(|s| s.store_quiet)
    }

    /// `None`: `peer` never pushed holdings (an older node; ask it the old way).
    pub fn may_hold_store(&self, peer: &PeerId, store_hash: &str) -> Option<bool> {
        let item = store_fingerprint(store_hash);
        let peers = self.peers.lock().expect("peer holdings poisoned");
        peers.get(peer).map(|s| s.store.contains(item))
    }

    /// May `peer`'s copy of this path be a custom build (no upstream signature)? `None`:
    /// `peer` never pushed holdings (treat as custom).
    pub fn may_be_custom(&self, peer: &PeerId, store_hash: &str) -> Option<bool> {
        let item = store_fingerprint(store_hash);
        let peers = self.peers.lock().expect("peer holdings poisoned");
        peers.get(peer).map(|s| s.custom.contains(item))
    }

    /// Gather only positive hints for this hash, bounded by MAX_HOLDINGS_PEERS.
    /// The rotating routing sample breaks ties within each trust class. No
    /// connection or liveness lock is taken while reading holdings.
    pub(crate) fn store_routes(&self, store_hash: &str, page: &[PeerId]) -> Vec<PeerId> {
        let item = store_fingerprint(store_hash);
        let mut routes: Vec<_> = {
            let peers = self.peers.lock().expect("peer holdings poisoned");
            peers
                .iter()
                .filter(|(_, state)| state.store.contains(item))
                .map(|(&peer, state)| (peer, state.authenticated && state.custom.contains(item)))
                .collect()
        };
        routes.sort_unstable_by_key(|(peer, certified)| (!certified, !page.contains(peer)));
        routes.into_iter().map(|(peer, _)| peer).collect()
    }

    /// Unsigned positives are routing hints only. An absent custom bit on a
    /// second copy cannot declassify a trusted producer's private path.
    pub fn known_custom_store(&self, store_hash: &str) -> bool {
        let item = store_fingerprint(store_hash);
        self.peers
            .lock()
            .expect("peer holdings poisoned")
            .values()
            .any(|state| {
                state.authenticated && state.store.contains(item) && state.custom.contains(item)
            })
    }

    /// `None`: `peer` never pushed holdings.
    pub fn may_hold_nar(&self, peer: &PeerId, nar_hash_sha256: &[u8; 32]) -> Option<bool> {
        let item = nar_fingerprint(nar_hash_sha256);
        let peers = self.peers.lock().expect("peer holdings poisoned");
        peers.get(peer).map(|s| s.nar.contains(item))
    }

    /// Forget peers for which `keep` is false (disconnected ones).
    pub fn retain(&self, mut keep: impl FnMut(&PeerId) -> bool) {
        self.peers
            .lock()
            .expect("peer holdings poisoned")
            .retain(|peer, _| keep(peer));
    }

    /// (peers, bytes of set payload held) for observability.
    pub fn footprint(&self) -> (usize, usize) {
        let peers = self.peers.lock().expect("peer holdings poisoned");
        let bytes = peers.values().map(|state| state.bytes()).sum();
        (peers.len(), bytes)
    }
}

/// What this node can serve right now, as fingerprints.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalHoldings {
    pub store: BTreeSet<u64>,
    pub nar: BTreeSet<u64>,
    /// Store fingerprints of held paths without an upstream signature.
    pub custom: BTreeSet<u64>,
    /// The store was unchanged since the scan the `store` set reflects (one stat at
    /// snapshot time): the set names every `/nix/store` entry that exists, so a "not
    /// held" answer from a quiet snapshot is trustworthy for absence. The fallback
    /// (`false`, also what a legacy push decodes to) keeps consumers asking.
    pub store_quiet: bool,
}

impl LocalHoldings {
    pub fn len(&self) -> usize {
        self.store.len()
    }
    pub fn is_empty(&self) -> bool {
        self.store.is_empty()
    }
}

/// How many generations of deltas the publisher keeps; a peer further behind gets a full set.
const HISTORY: usize = 64;

/// Each Bloom filter has its own capacity. Custom holdings are always exact.
#[derive(Debug, Default)]
struct BloomChurn {
    len_at_refresh: usize,
    removed: usize,
}

impl BloomChurn {
    fn needs_refresh(&mut self, len: usize, removed: usize) -> bool {
        self.removed += removed;
        // Even an empty receiver has one word. Use its actual item capacity
        // for growth, keeping the small-removal tolerance independent.
        let growth_base = self
            .len_at_refresh
            .max(u64::BITS as usize / BLOOM_BITS_PER_ITEM);
        self.removed > (self.len_at_refresh / 4).max(4) || len > growth_base * 3 / 2
    }

    fn reset(&mut self, len: usize) {
        self.len_at_refresh = len;
        self.removed = 0;
    }
}

/// Sender side: turns successive snapshots of [`LocalHoldings`] into generations and
/// decides, per receiver ack, whether a delta or a full set goes out. Pure; the push
/// loop owns the IO.
#[derive(Debug)]
pub struct HoldingsPublisher {
    encoding: HoldingsEncoding,
    generation: u64,
    current: Arc<LocalHoldings>,
    /// (generation reached, delta that reached it), oldest first.
    history: VecDeque<(u64, HoldingsDelta)>,
    store_churn: BloomChurn,
    nar_churn: BloomChurn,
}

fn diff(old: &BTreeSet<u64>, new: &BTreeSet<u64>) -> (Vec<u64>, Vec<u64>) {
    (
        new.difference(old).copied().collect(),
        old.difference(new).copied().collect(),
    )
}

impl HoldingsPublisher {
    pub fn new(encoding: HoldingsEncoding) -> Self {
        Self {
            encoding,
            generation: 1,
            current: Arc::default(),
            history: VecDeque::new(),
            store_churn: BloomChurn::default(),
            nar_churn: BloomChurn::default(),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn encoding(&self) -> HoldingsEncoding {
        self.encoding
    }

    /// Record a new snapshot; returns whether it changed anything. A `store_quiet` flip
    /// counts as a change: it is pushed as an empty delta (the sets did not move), so a
    /// receiver learns the sender's freshness within one push tick instead of at the
    /// 10 s keepalive.
    pub fn update(&mut self, next: LocalHoldings) -> bool {
        self.update_snapshot(Arc::new(next))
    }

    fn update_snapshot(&mut self, next: Arc<LocalHoldings>) -> bool {
        if Arc::ptr_eq(&self.current, &next) {
            return false;
        }
        let (store_added, store_removed) = diff(&self.current.store, &next.store);
        let (nar_added, nar_removed) = diff(&self.current.nar, &next.nar);
        let (custom_added, custom_removed) = diff(&self.current.custom, &next.custom);
        let delta = HoldingsDelta {
            store_added,
            store_removed,
            nar_added,
            nar_removed,
            custom_added,
            custom_removed,
        };
        let quiet_changed = self.current.store_quiet != next.store_quiet;
        if delta.is_empty() && !quiet_changed {
            self.current = next;
            return false;
        }
        self.generation += 1;
        if self.encoding == HoldingsEncoding::Bloom {
            let refresh_store = self
                .store_churn
                .needs_refresh(next.store.len(), delta.store_removed.len());
            let refresh_nar = self
                .nar_churn
                .needs_refresh(next.nar.len(), delta.nar_removed.len());
            if refresh_store || refresh_nar {
                // A Bloom receiver cannot erase removals or resize its filter
                // using deltas. Make this generation the oldest usable base
                // for every receiver, including those scheduled on later ticks.
                // Sending a full set to a newcomer never changes that floor.
                self.history.clear();
                self.store_churn.reset(next.store.len());
                self.nar_churn.reset(next.nar.len());
                self.current = next;
                return true;
            }
        }
        self.history.push_back((self.generation, delta));
        while self.history.len() > HISTORY {
            self.history.pop_front();
        }
        self.current = next;
        true
    }

    pub fn full(&self) -> HoldingsMessage {
        HoldingsMessage::Full {
            generation: self.generation,
            store_quiet: self.current.store_quiet,
            store: HoldingsSet::build(self.encoding, &self.current.store),
            nar: HoldingsSet::build(self.encoding, &self.current.nar),
            custom: HoldingsSet::build(HoldingsEncoding::Exact, &self.current.custom),
        }
    }

    /// The message for a receiver that acked `acked` (0: nothing). `None`: it is current.
    pub fn message_for(&self, acked: u64) -> Option<HoldingsMessage> {
        if acked == self.generation {
            return None;
        }
        if acked == 0 || acked > self.generation {
            return Some(self.full());
        }
        let Some(oldest_base) = self.history.front().map(|(g, _)| g - 1) else {
            return Some(self.full());
        };
        if acked < oldest_base {
            return Some(self.full());
        }
        // Net change since `acked`: replay the deltas after it.
        let mut store = (BTreeSet::new(), BTreeSet::new());
        let mut nar = (BTreeSet::new(), BTreeSet::new());
        let mut custom = (BTreeSet::new(), BTreeSet::new());
        for (_, delta) in self.history.iter().filter(|(g, _)| *g > acked) {
            for (net, added, removed) in [
                (&mut store, &delta.store_added, &delta.store_removed),
                (&mut nar, &delta.nar_added, &delta.nar_removed),
                (&mut custom, &delta.custom_added, &delta.custom_removed),
            ] {
                for item in added {
                    net.1.remove(item);
                    net.0.insert(*item);
                }
                for item in removed {
                    net.0.remove(item);
                    net.1.insert(*item);
                }
            }
        }
        Some(HoldingsMessage::Delta {
            base: acked,
            generation: self.generation,
            store_quiet: self.current.store_quiet,
            delta: HoldingsDelta {
                store_added: store.0.into_iter().collect(),
                store_removed: store.1.into_iter().collect(),
                nar_added: nar.0.into_iter().collect(),
                nar_removed: nar.1.into_iter().collect(),
                custom_added: custom.0.into_iter().collect(),
                custom_removed: custom.1.into_iter().collect(),
            },
        })
    }

    /// An empty delta at the current generation: a cheap "are we in sync?" probe that
    /// never changes the receiver's state; its ack says what the receiver holds.
    pub fn keepalive(&self) -> HoldingsMessage {
        HoldingsMessage::Delta {
            base: self.generation,
            generation: self.generation,
            store_quiet: self.current.store_quiet,
            delta: HoldingsDelta::default(),
        }
    }
}

// ---- IO: the push protocol over libp2p streams ----------------------------------------

/// Implemented by the composition root: what this node can serve right now. Called at
/// most once per [`PUSH_TICK`] on a blocking worker. `None` while the node does
/// not know its holdings yet (startup): nothing is pushed, so peers ask the directory
/// instead of trusting an exact set that is still missing paths.
pub trait HoldingsSource: Send + Sync {
    fn holdings(&self) -> Option<LocalHoldings>;

    /// Reuse a snapshot for unchanged input so the publisher can skip all three diffs.
    fn snapshot(&self) -> Option<Arc<LocalHoldings>> {
        self.holdings().map(Arc::new)
    }
}

/// The invalidation hook the composition root wires into [`PeerHoldings`]: an accepted
/// push made some LAN peer admit store paths it did not hold before.
///
/// A consumer may keep state derived from "no peer holds X" - the daemon's narinfo
/// disk cache keeps a negative entry (an upstream-derived 404) for up to an hour -
/// and that state must be dropped for a path the moment a peer is known to hold it, or
/// the gain is hidden until the negative expires. This is a TRAIT (not a fabric ->
/// daemon edge) so `PeerHoldings` stays a pure set-holder: the daemon registers its
/// bridge with [`PeerHoldings::set_store_gain_observer`], keeping the crate graph
/// (daemon -> fabric) one-way.
///
/// Called AFTER the push is applied and the peers lock released, so an observer that
/// does slow work (small disk deletes) never stalls other pushes.
pub trait StoreGainObserver: Send + Sync {
    /// The store fingerprints newly held by some peer (a delta's adds, or an exact
    /// full set's diff against the set it replaced). Never fires for an empty gain.
    fn store_gained(&self, added: &[u64]);
    /// A Bloom full set replaced a peer's holdings: any path may be newly held, but a
    /// Bloom filter's additions cannot be enumerated - treat every cached absence of
    /// a peer-held path as suspect.
    fn store_gained_unknown(&self);
}

/// Which store fingerprints one accepted push newly gained, for the observer. Every
/// refusal / no-change path leaves `apply` before this is inspected, so an empty
/// gain is the only "nothing happened" case left.
enum GainedStore {
    /// The fingerprints this push newly gained (possibly none).
    Items(Vec<u64>),
    /// A Bloom full set replaced the set: new holdings may exist but cannot be listed.
    Unknown,
}

/// Which store fingerprints a FULL-set push newly gains, for the invalidation
/// observer. Over-reporting is always safe (an over-notified consumer just
/// re-fetches); under-reporting is not, so a first push reports the WHOLE new set
/// and a Bloom replacement reports "unknown".
fn gained_by_full(old: Option<&HoldingsSet>, new: &HoldingsSet) -> GainedStore {
    if old == Some(new) {
        return GainedStore::Items(Vec::new());
    }
    let HoldingsSet::Exact(new_items) = new else {
        return GainedStore::Unknown;
    };
    match old {
        Some(HoldingsSet::Exact(old_items)) => {
            GainedStore::Items(exact_gained(old_items, new_items))
        }
        // A first push from this peer, or the old set was itself a Bloom filter
        // (fuzzy membership): the safe superset is the whole new set.
        _ => GainedStore::Items(new_items.clone()),
    }
}

/// `new` items absent from `old`. Both exact sets are sorted (the wire decoder
/// enforces strictly increasing), so a binary search per new item suffices.
fn exact_gained(old: &[u64], new: &[u64]) -> Vec<u64> {
    new.iter()
        .filter(|item| old.binary_search(item).is_err())
        .copied()
        .collect()
}

/// How often the local snapshot is diffed and out-of-step peers are pushed to.
pub const PUSH_TICK: Duration = Duration::from_millis(200);
/// How often an in-sync peer gets an empty probe, so a receiver that lost its state
/// (restart without a new connection) is noticed and re-sent a full set.
pub const KEEPALIVE: Duration = Duration::from_secs(10);
/// Bound on one push exchange (open, write, ack).
pub const PUSH_TIMEOUT: Duration = Duration::from_secs(10);
/// A peer that does not speak the protocol (an older node) is retried this late.
const UNSUPPORTED_RETRY: Duration = Duration::from_secs(60);

/// The receive + push loops; dropping it stops both.
pub use crate::swarm::abort::AbortOnDropHandle as LanHoldingsTask;

#[derive(Debug)]
struct PushTarget {
    turn: u64,
    restart_after: Instant,
    connection: ConnectionId,
    acked: u64,
    retry_after: Instant,
    startup_retry_used: bool,
    last_push: Option<Instant>,
    in_flight: bool,
    full_refresh: bool,
}

// Reserve an identity before reading the fixed certificate, independently
// of the much larger body budget. Allow one header per connected identity
// up to the swarm's connection ceiling, including across protocol versions.
const MAX_HOLDINGS_RECEIVES: usize = 256;
const MAX_HOLDINGS_BODIES: usize = 4;

struct ReceiveSlots {
    peers: Mutex<BTreeSet<PeerId>>,
    checks: Arc<Semaphore>,
    bodies: Arc<Semaphore>,
    hints: Arc<Semaphore>,
}

struct ReceiveLease {
    slots: Arc<ReceiveSlots>,
    peer: PeerId,
}

impl Drop for ReceiveLease {
    fn drop(&mut self) {
        self.slots
            .peers
            .lock()
            .expect("holdings admission poisoned")
            .remove(&self.peer);
    }
}

impl ReceiveSlots {
    fn new(has_trusted_keys: bool) -> Arc<Self> {
        Arc::new(Self {
            peers: Mutex::default(),
            checks: Arc::new(Semaphore::new(MAX_HOLDINGS_BODIES)),
            bodies: Arc::new(Semaphore::new(MAX_HOLDINGS_BODIES)),
            hints: Arc::new(Semaphore::new(
                MAX_HOLDINGS_BODIES - usize::from(has_trusted_keys),
            )),
        })
    }

    fn begin(self: &Arc<Self>, peer: PeerId) -> Option<ReceiveLease> {
        let mut peers = self.peers.lock().expect("holdings admission poisoned");
        if peers.len() >= MAX_HOLDINGS_RECEIVES || !peers.insert(peer) {
            return None;
        }
        Some(ReceiveLease {
            slots: self.clone(),
            peer,
        })
    }
}

impl ReceiveLease {
    fn body(
        self,
        verified: bool,
    ) -> Option<(Self, OwnedSemaphorePermit, Option<OwnedSemaphorePermit>)> {
        let hint = if verified {
            None
        } else {
            Some(self.slots.hints.clone().try_acquire_owned().ok()?)
        };
        let body = self.slots.bodies.clone().try_acquire_owned().ok()?;
        Some((self, body, hint))
    }

    async fn verify(
        self,
        proof: [u8; 96],
        trusted: Arc<Vec<[u8; 32]>>,
    ) -> Result<(Self, bool), String> {
        let check = self
            .slots
            .checks
            .clone()
            .acquire_owned()
            .await
            .expect("checks never closed");
        tokio::task::spawn_blocking(move || {
            let _check = check;
            let verified = certified(self.peer, &proof, &trusted);
            (self, verified)
        })
        .await
        .map_err(|e| e.to_string())
    }
}

async fn read_message(stream: &mut libp2p::Stream) -> Result<HoldingsMessage, String> {
    let mut size = [0u8; 4];
    stream
        .read_exact(&mut size)
        .await
        .map_err(|e| e.to_string())?;
    let size = u32::from_be_bytes(size) as usize;
    if size > MAX_HOLDINGS_MESSAGE {
        return Err("holdings message too large".into());
    }
    let mut bytes = vec![0u8; size];
    stream
        .read_exact(&mut bytes)
        .await
        .map_err(|e| e.to_string())?;
    HoldingsMessage::decode(&bytes)
}

/// One push: write the framed message, read the receiver's ack.
async fn push_once(
    mut control: libp2p_stream::Control,
    peer: PeerId,
    connection: ConnectionId,
    protocol: StreamProtocol,
    bytes: Vec<u8>,
    certificate: Option<[u8; 96]>,
) -> Result<u64, PushError> {
    let exchange = async {
        let mut stream = control
            .open_stream_on_connection(peer, connection, protocol)
            .await
            .map_err(|e| match e {
                libp2p_stream::OpenStreamError::UnsupportedProtocol(_) => PushError::Unsupported,
                other if crate::swarm::open_queue_full(&other) => PushError::LocalQueueFull,
                other => PushError::Failed(other.to_string()),
            })?;
        let io = |e: std::io::Error| PushError::Failed(e.to_string());
        if let Some(proof) = certificate {
            stream.write_all(&proof).await.map_err(io)?;
        }
        stream
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .await
            .map_err(io)?;
        stream.write_all(&bytes).await.map_err(io)?;
        stream.flush().await.map_err(io)?;
        let mut ack = [0u8; 8];
        stream.read_exact(&mut ack).await.map_err(io)?;
        let _ = stream.close().await;
        Ok(u64::from_be_bytes(ack))
    };
    tokio::time::timeout(PUSH_TIMEOUT, exchange)
        .await
        .unwrap_or_else(|_| Err(PushError::Failed("push timed out".into())))
}

#[derive(Debug)]
enum PushError {
    LocalQueueFull,
    Unsupported,
    Failed(String),
}

#[derive(Default)]
struct PushSchedule {
    next_turn: u64,
    targets: HashMap<PeerId, PushTarget>,
}

impl PushSchedule {
    fn retain(&mut self, live: &HashMap<PeerId, ConnectionId>, now: Instant) {
        // A disappearing connection must not erase a pending completion or
        // its retry deadline. Keep only peers still paying down a delay.
        // Four sends per 200ms tick and a maximum 60s retry normally leave
        // at most 1200 such peers. Enforce an independent memory bound too.
        const MAX_DETACHED: usize = 2048;
        let mut detached = 0;
        self.targets.retain(|peer, target| {
            if live.contains_key(peer) || target.in_flight {
                return true;
            }
            if (now < target.retry_after
                || target.last_push.is_some_and(|last| now < last + KEEPALIVE))
                && detached < MAX_DETACHED
            {
                detached += 1;
                return true;
            }
            false
        });
    }

    fn complete(
        &mut self,
        peer: PeerId,
        connection: ConnectionId,
        sent: usize,
        generation_sent: u64,
        result: Result<u64, PushError>,
        now: Instant,
    ) {
        let Some(target) = self.targets.get_mut(&peer) else {
            return;
        };
        if target.connection != connection {
            return;
        }
        target.in_flight = false;
        match result {
            Ok(ack) => {
                tracing::debug!(%peer, sent, ack, "LAN holdings pushed");
                target.acked = if ack == generation_sent { ack } else { 0 };
                if target.acked == 0 {
                    target.retry_after = now + KEEPALIVE;
                }
            }
            Err(PushError::LocalQueueFull) => {
                // Preserve the last ACK. Avoid rebuilding a full set or a
                // large delta every tick while the local queue is saturated.
                let delay = if target.full_refresh || sent > 64 * 1024 {
                    KEEPALIVE
                } else {
                    PUSH_TICK
                };
                target.retry_after = now + delay;
            }
            Err(PushError::Unsupported) => {
                tracing::info!(%peer, "LAN peer does not speak the holdings protocol");
                // The remote can finish its bootstrap handshake before
                // registering the receive loop. Retry once during startup.
                let delay = if target.startup_retry_used {
                    UNSUPPORTED_RETRY
                } else {
                    Duration::from_secs(2)
                };
                target.startup_retry_used = true;
                target.retry_after = now + delay;
            }
            Err(PushError::Failed(why)) => {
                tracing::debug!(%peer, %why, "LAN holdings push failed; will retry");
                target.acked = 0;
                target.retry_after = now + KEEPALIVE;
            }
        }
    }

    fn pending(
        &mut self,
        publisher: &mut HoldingsPublisher,
        mut connected: Vec<(PeerId, ConnectionId)>,
        in_flight: usize,
        now: Instant,
    ) -> impl Iterator<Item = (PeerId, ConnectionId, HoldingsMessage)> {
        // Ticket new peers at the tail, then serve the oldest ready peer.
        // Hash map iteration order can change even for a stable peer set.
        for &(peer, connection) in &connected {
            self.targets.entry(peer).or_insert_with(|| {
                self.next_turn += 1;
                PushTarget {
                    turn: self.next_turn,
                    restart_after: now,
                    connection,
                    acked: 0,
                    retry_after: now,
                    startup_retry_used: false,
                    last_push: None,
                    in_flight: false,
                    full_refresh: false,
                }
            });
        }
        connected.sort_by_cached_key(|(peer, _)| self.targets[peer].turn);
        // Produce and encode just one message at a time. Never materialize
        // a full snapshot merely to decide which peer gets a slot.
        connected
            .into_iter()
            .filter_map(move |(peer, connection)| {
                let target = self.targets.get_mut(&peer)?;
                if target.in_flight || now < target.retry_after {
                    return None;
                }
                if target.connection != connection {
                    // A restart needs a full set. Wait for any old connection's
                    // completion and cooldown before resetting the generation.
                    // Allow one quick recovery. Repeated connection churn
                    // must not buy a full set per tick even with valid acks.
                    if target.last_push.is_some() {
                        if now < target.restart_after {
                            return None;
                        }
                        target.restart_after = now + KEEPALIVE;
                    }
                    target.connection = connection;
                    target.acked = 0;
                }
                let message = match publisher.message_for(target.acked) {
                    Some(message) => message,
                    None if target
                        .last_push
                        .is_some_and(|last| now.duration_since(last) >= KEEPALIVE) =>
                    {
                        publisher.keepalive()
                    }
                    None => return None,
                };
                self.next_turn += 1;
                target.turn = self.next_turn;
                target.in_flight = true;
                target.full_refresh = matches!(message, HoldingsMessage::Full { .. });
                target.last_push = Some(now);
                Some((peer, connection, message))
            })
            .take(4usize.saturating_sub(in_flight))
    }

    #[cfg(test)]
    fn batch(
        &mut self,
        publisher: &mut HoldingsPublisher,
        connected: Vec<(PeerId, ConnectionId)>,
        in_flight: usize,
        now: Instant,
    ) -> Vec<(PeerId, ConnectionId, HoldingsMessage)> {
        self.pending(publisher, connected, in_flight, now).collect()
    }
}

impl SwarmHandle {
    fn accept_holdings(
        &self,
        protocol: StreamProtocol,
    ) -> Result<libp2p_stream::IncomingStreams, String> {
        // Allow one burst of publishers before the accept loop next polls.
        // The channel sender already owns one slot. All streams still pass
        // through the connection, identity and body limits in the loop.
        self.metadata_control()
            .accept_with_backlog(protocol, MAX_HOLDINGS_BODIES - 1)
            .map_err(|e| e.to_string())
    }

    /// Run the LAN holdings exchange: accept pushes from LAN peers into
    /// [`SwarmHandle::lan_holdings`] and, with a `source`, push this node's holdings to
    /// every LAN-connected peer. Refused without LAN confinement.
    pub fn run_lan_holdings(
        &self,
        source: Option<(HoldingsEncoding, Arc<dyn HoldingsSource>)>,
    ) -> Result<LanHoldingsTask, String> {
        self.run_certified_lan_holdings(source, None, Vec::new())
    }

    /// Signing publishers send a fixed-size peer certificate before each frame.
    /// Unsigned v2/v3 streams remain available for keyless routing.
    pub fn run_certified_lan_holdings(
        &self,
        source: Option<(HoldingsEncoding, Arc<dyn HoldingsSource>)>,
        certificate: Option<[u8; 96]>,
        trusted: Vec<[u8; 32]>,
    ) -> Result<LanHoldingsTask, String> {
        let protocol = self.lan_holdings_protocol()?;
        let signed = StreamProtocol::try_from_owned(format!("{protocol}/certified/1"))
            .map_err(|e| e.to_string())?;
        let trusted = Arc::new(trusted);
        // The pre-store_quiet stream is still accepted: a legacy peer's pushes keep its
        // positive routing alive here, and decode gives them store_quiet=false, so an
        // old peer is never trusted for absence (the ask still runs).
        let legacy = self.lan_holdings_protocol_v2()?;
        let mut incoming = {
            let current = self.accept_holdings(protocol.clone())?;
            let old = self.accept_holdings(legacy)?;
            let auth = self.accept_holdings(signed.clone())?;
            futures::stream::select(
                futures::stream::select(current, old).map(|s| (false, s)),
                auth.map(|s| (true, s)),
            )
            .fuse()
            .boxed()
        };
        let protocol = if certificate.is_some() {
            signed
        } else {
            protocol
        };
        let handle = self.clone();
        let slots = ReceiveSlots::new(!trusted.is_empty());
        Ok(LanHoldingsTask::new(tokio::spawn(async move {
            let mut publisher = source
                .as_ref()
                .map(|(encoding, _)| HoldingsPublisher::new(*encoding));
            let mut schedule = PushSchedule::default();
            let mut snapshots = tokio::task::JoinSet::new();
            let mut receives = tokio::task::JoinSet::new();
            let mut pushes = tokio::task::JoinSet::new();
            // The peer must be recoverable even when a push task panics.
            let mut owners = HashMap::new();
            let mut tick = tokio::time::interval(PUSH_TICK);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    Some(_) = receives.join_next(), if !receives.is_empty() => {}
                    Some(done) = pushes.join_next_with_id(), if !pushes.is_empty() => {
                        let (id, result) = match done {
                            Ok(pair) => pair,
                            Err(err) => (err.id(), Err(PushError::Failed(err.to_string()))),
                        };
                        let (peer, connection, sent, generation_sent) = owners.remove(&id).expect("push owner missing");
                        schedule.complete(peer,connection,sent,generation_sent,result,Instant::now());
                    }
                    item = incoming.next() => {
                        let Some((signed_frame,(peer, connection, mut stream))) = item else { break };
                        if !handle.metadata_connection_permitted(peer, connection) { continue; }
                        let Some(lease) = slots.begin(peer) else { continue };
                        let holdings = handle.lan_holdings().clone();
                        let trusted = trusted.clone();
                        receives.spawn(async move {
                            let exchange = async {
                                let (lease, verified) = if signed_frame {
                                    let mut proof = [0;96];
                                    stream.read_exact(&mut proof).await.map_err(|e|e.to_string())?;
                                    lease.verify(proof, trusted).await?
                                } else { (lease, false) };
                                let Some(permit) = lease.body(verified) else { return Ok::<(), String>(()) };
                                let message = read_message(&mut stream).await?;
                                let generation = message.generation();
                                let (ack, _permit) = tokio::task::spawn_blocking(move || {
                                    (holdings.apply_inner(peer, message, verified),permit)
                                }).await.map_err(|e|e.to_string())?;
                                tracing::debug!(%peer, generation, ack, "LAN holdings received");
                                stream.write_all(&ack.to_be_bytes()).await.map_err(|e| e.to_string())?;
                                stream.close().await.map_err(|e| e.to_string())
                            };
                            match tokio::time::timeout(PUSH_TIMEOUT, exchange).await {
                                Ok(Ok(())) => {}
                                Ok(Err(why)) => tracing::debug!(%peer, %why, "LAN holdings push rejected"),
                                Err(_) => tracing::debug!(%peer, "LAN holdings push timed out"),
                            }
                        });
                    }
                    _ = tick.tick() => {
                        let connected = handle.lan_connected_peers();
                        let live: HashMap<PeerId, ConnectionId> = connected.iter().copied().collect();
                        // Holdings of a peer we are no longer LAN-connected to are dropped; it
                        // pushes a full set again on its next connection.
                        handle.lan_holdings().retain(|peer| live.contains_key(peer));
                        schedule.retain(&live, Instant::now());
                        if connected.is_empty() { continue; }
                        let (Some(mut state), Some((_, source))) = (publisher.take(), source.as_ref()) else {
                            continue;
                        };
                        // Transfer the only publisher to the worker. A slow store
                        // stat or set diff cannot queue more work on later ticks,
                        // or cause a keepalive to repeat stale quiet information.
                        let source = source.clone();
                        snapshots.spawn_blocking(move || {
                            let Some(snapshot) = source.snapshot() else {
                                return (state, false);
                            };
                            if state.update_snapshot(snapshot) {
                                tracing::debug!(
                                    generation = state.generation(),
                                    encoding = ?state.encoding(),
                                    "LAN holdings changed"
                                );
                            }
                            (state, true)
                        });
                    }
                    Some(done) = snapshots.join_next(), if !snapshots.is_empty() => {
                        let (state, ready) = done.expect("LAN holdings snapshot worker failed");
                        let publisher = publisher.insert(state);
                        if !ready { continue; }
                        // Connections and acknowledgments can change during a refresh.
                        let connected = handle.lan_connected_peers();
                        let now = Instant::now();
                        for (peer, connection, message) in schedule.pending(publisher,connected,pushes.len(),now) {
                            let bytes = message.encode();
                            let generation_sent=message.generation();
                            let sent = bytes.len();
                            if matches!(message, HoldingsMessage::Full { .. }) {
                                tracing::info!(%peer, bytes = sent, generation = message.generation(), "LAN holdings full set pushed");
                            }
                            let control = handle.metadata_control();
                            let protocol = protocol.clone();
                            let task = pushes.spawn(push_once(control, peer, connection, protocol, bytes,certificate));
                            owners.insert(task.id(), (peer, connection, sent, generation_sent));
                        }
                    }
                }
            }
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perf55_local_queue_refusal_respects_failed_full_push_cooldown() {
        for local in [false, true] {
            let mut schedule = PushSchedule::default();
            let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
            publisher.update(holdings(0..128));
            let peer = PeerId::random();
            let connection = ConnectionId::new_unchecked(1);
            let start = Instant::now();
            let mut now = start;
            let mut attempts = Vec::new();
            while now <= start + KEEPALIVE {
                let batch = schedule.batch(&mut publisher, vec![(peer, connection)], 0, now);
                for (_, _, message) in batch {
                    assert!(matches!(message, HoldingsMessage::Full { .. }));
                    attempts.push(now.duration_since(start));
                    let error = if local {
                        PushError::LocalQueueFull
                    } else {
                        PushError::Failed("push timed out".into())
                    };
                    schedule.complete(
                        peer,
                        connection,
                        message.encode().len(),
                        message.generation(),
                        Err(error),
                        now,
                    );
                }
                now += PUSH_TICK;
            }
            assert_eq!(
                attempts,
                [Duration::ZERO, KEEPALIVE],
                "repeated refusals rebuilt an unacknowledged full set, local={local}"
            );
        }
    }

    #[test]
    fn perf55_local_queue_refusal_paces_bloom_refresh_after_ack() {
        let mut schedule = PushSchedule::default();
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Bloom);
        let snapshot = |count: u64| LocalHoldings {
            store: (0..count).collect(),
            ..Default::default()
        };
        publisher.update(snapshot(20_000));
        let peer = PeerId::random();
        let connection = ConnectionId::new_unchecked(1);
        let connected = vec![(peer, connection)];
        let now = Instant::now();
        let initial = schedule.batch(&mut publisher, connected.clone(), 0, now);
        let ack = initial[0].2.generation();
        schedule.complete(peer, connection, 0, ack, Ok(ack), now);

        // Bloom growth invalidates the acknowledged base. The replacement
        // still fits in 64 KiB but rebuilding it takes 280,000 bit probes.
        publisher.update(snapshot(40_000));
        let refresh = schedule.batch(&mut publisher, connected.clone(), 0, now);
        let message = &refresh[0].2;
        assert!(matches!(message, HoldingsMessage::Full { .. }));
        let sent = message.encode().len();
        assert!(sent < 64 * 1024);
        schedule.complete(
            peer,
            connection,
            sent,
            message.generation(),
            Err(PushError::LocalQueueFull),
            now,
        );
        let early = schedule.batch(&mut publisher, connected.clone(), 0, now + PUSH_TICK);
        assert!(
            early.is_empty(),
            "rebuilt a full Bloom refresh on the next tick"
        );
        let retry = schedule.batch(&mut publisher, connected, 0, now + KEEPALIVE);
        assert!(matches!(
            retry.as_slice(),
            [(_, _, HoldingsMessage::Full { .. })]
        ));
    }

    #[test]
    fn perf55_local_queue_refusal_preserves_acknowledged_holdings() {
        let mut schedule = PushSchedule::default();
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        publisher.update(holdings(0..10));
        let peer = PeerId::random();
        let connection = ConnectionId::new_unchecked(1);
        let now = Instant::now();
        let connected = vec![(peer, connection)];
        let initial = schedule.batch(&mut publisher, connected.clone(), 0, now);
        let ack = initial[0].2.generation();
        schedule.complete(peer, connection, 0, ack, Ok(ack), now);
        publisher.update(holdings(0..11));
        let delta = schedule.batch(&mut publisher, connected.clone(), 0, now);
        schedule.complete(
            peer,
            connection,
            0,
            delta[0].2.generation(),
            Err(PushError::LocalQueueFull),
            now,
        );
        let retry = schedule.batch(&mut publisher, connected, 0, now + PUSH_TICK);
        assert!(
            matches!(retry.as_slice(), [(_, _, HoldingsMessage::Delta { base, .. })] if *base == ack)
        );
    }

    #[test]
    fn security_sec55_zero_ack_cooldown_survives_connection_replacement_and_disconnect() {
        for disconnect in [false, true] {
            let mut schedule = PushSchedule::default();
            let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
            publisher.update(holdings(0..128));
            let peer = PeerId::random();
            let start = Instant::now();
            let old = ConnectionId::new_unchecked(1);
            let new = ConnectionId::new_unchecked(2);
            let initial = schedule.batch(&mut publisher, vec![(peer, old)], 0, start);
            assert_eq!(initial.len(), 1);
            let bytes = initial[0].2.encode().len();
            schedule.complete(peer, old, bytes, initial[0].2.generation(), Ok(0), start);
            if disconnect {
                schedule.retain(&HashMap::new(), start);
            }
            schedule.retain(&HashMap::from([(peer, new)]), start);
            let early = schedule.batch(&mut publisher, vec![(peer, new)], 0, start + PUSH_TICK);
            assert!(
                early.is_empty(),
                "zero ack caused another {bytes}-byte full set within one tick, disconnect={disconnect}"
            );
            let retry = schedule.batch(&mut publisher, vec![(peer, new)], 0, start + KEEPALIVE);
            assert!(
                matches!(retry.as_slice(), [(_, c, HoldingsMessage::Full { .. })] if *c == new)
            );
        }
    }

    #[test]
    fn security_sec55_two_silent_groups_cannot_starve_the_ninth_peer() {
        // Keep a stable connection order. Eight peers hold their streams
        // until timeout, so each group cools down while the other is busy.
        let connected: Vec<_> = (0..9)
            .map(|id| (PeerId::random(), ConnectionId::new_unchecked(id)))
            .collect();
        let healthy = connected[8].0;
        let mut schedule = PushSchedule::default();
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        publisher.update(holdings(0..128));
        let mut now = Instant::now();
        for _ in 0..3 {
            let batch = schedule.batch(&mut publisher, connected.clone(), 0, now);
            assert!(batch.len() <= 4);
            if batch.iter().any(|(peer, _, _)| *peer == healthy) {
                return;
            }
            now += PUSH_TIMEOUT;
            for (peer, connection, message) in batch {
                schedule.complete(
                    peer,
                    connection,
                    message.encode().len(),
                    message.generation(),
                    Err(PushError::Failed("timeout".into())),
                    now,
                );
            }
        }
        panic!("healthy peer did not receive a slot in three rounds");
    }

    #[test]
    fn prop_perf31_certified_holder_precedes_unsigned_positives_on_any_page() {
        use crate::metadata::LAN_METADATA_FANOUT;
        use proptest::prelude::*;
        let hash = "0123456789abcdfghijklmnpqrsvwxyz";
        let receiver = PeerHoldings::default();
        let peers: Vec<_> = (0..MAX_HOLDINGS_PEERS).map(|_| PeerId::random()).collect();
        for (i, &peer) in peers.iter().enumerate() {
            let present = HoldingsSet::Exact(vec![store_fingerprint(hash)]);
            assert_eq!(
                receiver.apply_inner(
                    peer,
                    HoldingsMessage::Full {
                        generation: 1,
                        store_quiet: true,
                        store: present.clone(),
                        custom: present,
                        nar: HoldingsSet::Exact(vec![]),
                    },
                    i == 0
                ),
                1
            );
        }
        prop_runner()
            .run(&(0..peers.len()), |start| {
                let page: Vec<_> = peers
                    .iter()
                    .cycle()
                    .skip(start)
                    .take(LAN_METADATA_FANOUT)
                    .copied()
                    .collect();
                let routes = receiver.store_routes(hash, &page);
                prop_assert_eq!(routes.first(), Some(&peers[0]));
                prop_assert!(
                    routes[1..LAN_METADATA_FANOUT]
                        .iter()
                        .all(|peer| page.contains(peer))
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn prop_security_sec55_fair_even_when_peer_order_changes() {
        use proptest::prelude::*;
        prop_runner()
            .run(&(1usize..33, any::<[u8; 8]>()), |(count, rotations)| {
                let mut connected: Vec<_> = (0..count)
                    .map(|id| (PeerId::random(), ConnectionId::new_unchecked(id)))
                    .collect();
                let mut schedule = PushSchedule::default();
                let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
                publisher.update(holdings(0..4));
                let mut now = Instant::now();
                let mut seen = BTreeSet::new();
                for rotation in rotations.into_iter().take(count.div_ceil(4)) {
                    connected.rotate_left(usize::from(rotation) % count);
                    let batch = schedule.batch(&mut publisher, connected.clone(), 0, now);
                    prop_assert!(batch.len() <= 4);
                    for (peer, connection, message) in batch {
                        seen.insert(peer);
                        schedule.complete(
                            peer,
                            connection,
                            message.encode().len(),
                            message.generation(),
                            Ok(0),
                            now,
                        );
                    }
                    now += KEEPALIVE;
                }
                prop_assert_eq!(seen.len(), count);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn security_sec55_disconnect_before_completion_keeps_retry_and_restart_semantics() {
        for success in [true, false] {
            let mut schedule = PushSchedule::default();
            let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
            publisher.update(holdings(0..4));
            let peer = PeerId::random();
            let start = Instant::now();
            let old = ConnectionId::new_unchecked(1);
            let new = ConnectionId::new_unchecked(2);
            let batch = schedule.batch(&mut publisher, vec![(peer, old)], 0, start);
            let generation = batch[0].2.generation();
            schedule.retain(&HashMap::new(), start);
            let now = start + PUSH_TICK;
            assert!(
                schedule
                    .batch(&mut publisher, vec![(peer, new)], 1, now)
                    .is_empty()
            );
            schedule.complete(
                peer,
                old,
                batch[0].2.encode().len(),
                generation,
                Ok(if success { generation } else { 0 }),
                now,
            );
            if !success {
                schedule.retain(&HashMap::new(), now);
                assert!(
                    schedule
                        .batch(&mut publisher, vec![(peer, new)], 0, now)
                        .is_empty()
                );
            }
            let retry = now + if success { Duration::ZERO } else { KEEPALIVE };
            let batch = schedule.batch(&mut publisher, vec![(peer, new)], 0, retry);
            assert!(
                matches!(batch.as_slice(), [(_, c, HoldingsMessage::Full { .. })] if *c == new)
            );
            schedule.complete(
                peer,
                new,
                batch[0].2.encode().len(),
                generation,
                Ok(0),
                retry,
            );
            schedule.retain(&HashMap::new(), retry + KEEPALIVE);
            assert!(schedule.targets.is_empty());
        }
    }

    #[test]
    fn security_sec55_unsent_peers_do_not_consume_detached_cooldowns() {
        let mut schedule = PushSchedule::default();
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        publisher.update(holdings(0..4));
        let now = Instant::now();
        let peers = (0..64)
            .map(|i| (PeerId::random(), ConnectionId::new_unchecked(i)))
            .collect();
        let sent = schedule.batch(&mut publisher, peers, 3, now);
        assert_eq!(sent.len(), 1);
        let (peer, connection, message) = &sent[0];
        schedule.complete(
            *peer,
            *connection,
            message.encode().len(),
            message.generation(),
            Ok(0),
            now,
        );
        schedule.retain(&HashMap::new(), now);
        assert_eq!(schedule.targets.len(), 1);
        assert!(schedule.targets.contains_key(peer));
    }

    #[test]
    fn security_sec55_acked_reconnects_allow_one_immediate_restart() {
        let start = Instant::now();
        let peer = PeerId::random();
        let mut schedule = PushSchedule::default();
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        publisher.update(holdings(0..4));
        for n in 0..=51 {
            let now = start + PUSH_TICK * n;
            let conn = ConnectionId::new_unchecked(n as usize);
            schedule.retain(&HashMap::new(), now);
            let batch = schedule.batch(&mut publisher, vec![(peer, conn)], 0, now);
            let due = n < 2 || now >= start + PUSH_TICK + KEEPALIVE;
            assert_eq!(batch.len(), usize::from(due), "reconnect {n}");
            if due {
                let message = &batch[0].2;
                assert!(matches!(message, HoldingsMessage::Full { .. }));
                schedule.complete(
                    peer,
                    conn,
                    message.encode().len(),
                    message.generation(),
                    Ok(message.generation()),
                    now,
                );
            }
        }
    }

    fn items(range: std::ops::Range<u64>) -> BTreeSet<u64> {
        range.map(|i| fingerprint(b'x', &i.to_be_bytes())).collect()
    }

    fn holdings(range: std::ops::Range<u64>) -> LocalHoldings {
        LocalHoldings {
            store: items(range.clone()),
            nar: range
                .clone()
                .map(|i| fingerprint(b'y', &i.to_be_bytes()))
                .collect(),
            custom: items(range).into_iter().filter(|i| i % 3 == 0).collect(),
            store_quiet: false,
        }
    }

    #[test]
    fn both_encodings_have_no_false_negatives_and_bloom_stays_near_one_percent() {
        let held = items(0..5000);
        let absent = items(5000..25_000);
        for encoding in [HoldingsEncoding::Exact, HoldingsEncoding::Bloom] {
            let set = HoldingsSet::build(encoding, &held);
            assert!(held.iter().all(|i| set.contains(*i)), "{encoding:?}");
            let false_positives = absent.iter().filter(|i| set.contains(**i)).count();
            match encoding {
                HoldingsEncoding::Exact => assert_eq!(false_positives, 0),
                // 1% of 20000 is 200; allow sampling noise but catch a broken filter.
                HoldingsEncoding::Bloom => assert!(false_positives < 400, "{false_positives}"),
            }
        }
    }

    #[test]
    fn messages_round_trip_and_reject_malformed_input() {
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        publisher.update(holdings(0..10));
        for encoding in [HoldingsEncoding::Exact, HoldingsEncoding::Bloom] {
            let mut p = HoldingsPublisher::new(encoding);
            p.update(holdings(0..10));
            let full = p.full();
            assert_eq!(HoldingsMessage::decode(&full.encode()).unwrap(), full);
        }
        p_round_trip_delta(&mut publisher);
        let bytes = publisher.full().encode();
        assert!(HoldingsMessage::decode(&bytes[..bytes.len() - 1]).is_err());
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(HoldingsMessage::decode(&trailing).is_err());
        let mut version = bytes.clone();
        version[0] = 1;
        assert!(HoldingsMessage::decode(&version).is_err());
        // An exact set out of order is rejected (a receiver relies on binary search).
        let unsorted = HoldingsMessage::Full {
            generation: 3,
            store_quiet: true,
            store: HoldingsSet::Exact(vec![2, 1]),
            nar: HoldingsSet::Exact(vec![]),
            custom: HoldingsSet::Exact(vec![]),
        };
        assert!(HoldingsMessage::decode(&unsorted.encode()).is_err());
    }

    fn p_round_trip_delta(publisher: &mut HoldingsPublisher) {
        let acked = publisher.generation();
        publisher.update(holdings(5..12));
        let delta = publisher.message_for(acked).unwrap();
        assert!(matches!(delta, HoldingsMessage::Delta { .. }));
        assert_eq!(HoldingsMessage::decode(&delta.encode()).unwrap(), delta);
    }

    #[test]
    fn receiver_follows_full_then_deltas_and_asks_for_full_when_out_of_step() {
        for encoding in [HoldingsEncoding::Exact, HoldingsEncoding::Bloom] {
            let peer = PeerId::random();
            let receiver = PeerHoldings::default();
            let mut publisher = HoldingsPublisher::new(encoding);
            publisher.update(holdings(0..100));
            let mut acked = 0;
            for next in [0..150, 10..150, 10..151] {
                publisher.update(holdings(next));
                let message = publisher.message_for(acked).unwrap();
                acked = receiver.apply(peer, message);
                assert_eq!(acked, publisher.generation());
                assert!(publisher.message_for(acked).is_none(), "in sync");
            }
            let held = holdings(10..151);
            let state = receiver.peers.lock().unwrap().get(&peer).unwrap().clone();
            assert!(held.store.iter().all(|item| state.store.contains(*item)));
            if encoding == HoldingsEncoding::Exact {
                let removed = items(0..10);
                let state = receiver.peers.lock().unwrap().get(&peer).unwrap().clone();
                assert!(removed.iter().all(|i| !state.store.contains(*i)));
            }
            // A receiver that restarted (no state) acks 0 to a delta: the sender goes full.
            let fresh = PeerHoldings::default();
            assert_eq!(fresh.apply(peer, publisher.keepalive()), 0);
            assert!(matches!(
                publisher.message_for(0),
                Some(HoldingsMessage::Full { .. })
            ));
            assert_eq!(fresh.may_hold_store(&PeerId::random(), "x"), None);
        }
    }

    /// Random snapshot evolution, random ack loss: an exact receiver always converges to
    /// the publisher's set, a Bloom one never misses a held item.
    #[test]
    fn receiver_converges_under_random_churn_and_lost_acks() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for encoding in [HoldingsEncoding::Exact, HoldingsEncoding::Bloom] {
            let peer = PeerId::random();
            let receiver = PeerHoldings::default();
            let mut publisher = HoldingsPublisher::new(encoding);
            let mut live: BTreeSet<u64> = BTreeSet::new();
            let mut acked = 0;
            for _ in 0..500 {
                for _ in 0..(next() % 5) {
                    let item = next() % 300;
                    if next() % 3 == 0 {
                        live.remove(&item);
                    } else {
                        live.insert(item);
                    }
                }
                publisher.update(LocalHoldings {
                    store: live.clone(),
                    nar: live.iter().map(|i| i + 1000).collect(),
                    custom: live.iter().filter(|i| *i % 2 == 1).copied().collect(),
                    // The fuzzed churn flips the store freshness too.
                    store_quiet: next() % 2 == 0,
                });
                let Some(message) = publisher.message_for(acked) else {
                    continue;
                };
                let message = HoldingsMessage::decode(&message.encode()).unwrap();
                let ack = receiver.apply(peer, message);
                if next() % 4 != 0 {
                    acked = ack; // otherwise the ack is lost; the sender keeps the old one
                }
                if ack == publisher.generation() {
                    let state = receiver.peers.lock().unwrap().get(&peer).unwrap().clone();
                    assert!(
                        live.iter().all(|i| state.store.contains(*i)),
                        "{encoding:?}"
                    );
                    assert!(live.iter().all(|i| state.nar.contains(i + 1000)));
                    if encoding == HoldingsEncoding::Exact {
                        assert_eq!(
                            *state.store,
                            HoldingsSet::Exact(live.iter().copied().collect())
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_receiver_far_behind_gets_a_full_set() {
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        publisher.update(holdings(0..1));
        let old = publisher.generation();
        for i in 1..(HISTORY as u64 + 5) {
            publisher.update(holdings(0..i + 1));
        }
        assert!(matches!(
            publisher.message_for(old),
            Some(HoldingsMessage::Full { .. })
        ));
    }

    #[test]
    fn bloom_publisher_resends_full_after_heavy_churn() {
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Bloom);
        publisher.update(holdings(0..100));
        let _ = publisher.full();
        let acked = publisher.generation();
        publisher.update(holdings(50..100));
        assert!(matches!(
            publisher.message_for(acked),
            Some(HoldingsMessage::Full { .. })
        ));
    }

    #[test]
    fn perf33_bloom_removals_refresh_every_stale_receiver() {
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Bloom);
        publisher.update(holdings(0..100));
        let old = publisher.full().generation();
        publisher.update(holdings(50..100));
        let first = publisher.message_for(old).unwrap();
        assert!(matches!(first, HoldingsMessage::Full { .. }));
        let fresh = first.generation();
        assert!(publisher.message_for(fresh).is_none());
        assert!(
            matches!(
                publisher.message_for(old),
                Some(HoldingsMessage::Full { .. })
            ),
            "refreshing one receiver left the next receiver with removed items"
        );
        // A peer may miss a scheduling round while the refreshed peers advance.
        publisher.update(holdings(50..101));
        assert!(matches!(
            publisher.message_for(fresh),
            Some(HoldingsMessage::Delta { .. })
        ));
        assert!(matches!(
            publisher.message_for(old),
            Some(HoldingsMessage::Full { .. })
        ));
    }

    #[test]
    fn perf33_bloom_growth_survives_unrelated_full_requests() {
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Bloom);
        publisher.update(holdings(0..100));
        let old = publisher.full().generation();
        publisher.update(holdings(0..140));
        assert!(matches!(
            publisher.message_for(old),
            Some(HoldingsMessage::Delta { .. })
        ));
        let intermediate = publisher.generation();
        // A newcomer receives a full set before the cumulative growth threshold.
        assert!(matches!(
            publisher.message_for(0),
            Some(HoldingsMessage::Full { .. })
        ));
        publisher.update(holdings(0..200));
        let current = publisher.message_for(0).unwrap().generation();
        for stale in [intermediate, old] {
            assert!(
                matches!(
                    publisher.message_for(stale),
                    Some(HoldingsMessage::Full { .. })
                ),
                "a new connection hid cumulative growth from an older receiver"
            );
        }
        assert!(publisher.message_for(current).is_none());
    }

    #[test]
    fn perf33_exact_receivers_still_use_deltas_after_churn() {
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        publisher.update(holdings(0..100));
        let old = publisher.full().generation();
        for range in [50..100, 50..300] {
            publisher.update(holdings(range));
            let _ = publisher.message_for(0);
            assert!(matches!(
                publisher.message_for(old),
                Some(HoldingsMessage::Delta { .. })
            ));
        }
    }

    fn check_nar_refresh(before: u64, after: u64) {
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Bloom);
        let mut inventory = holdings(0..1000);
        inventory.custom.clear();
        inventory.nar = holdings(0..before).nar;
        publisher.update(inventory.clone());
        let stale = publisher.full().generation();
        inventory.nar = holdings(0..after).nar;
        let expected = HoldingsSet::build(HoldingsEncoding::Bloom, &inventory.nar);
        publisher.update(inventory);
        for _ in 0..2 {
            let Some(HoldingsMessage::Full { nar, .. }) = publisher.message_for(stale) else {
                panic!("a fixed store hid NAR churn from {before} to {after}");
            };
            assert_eq!(nar, expected);
        }
        assert!(publisher.message_for(publisher.generation()).is_none());
    }

    #[test]
    fn perf34_nar_growth_resizes_bloom_despite_unchanged_store() {
        check_nar_refresh(0, 128);
    }

    #[test]
    fn perf34_nar_removals_rebuild_bloom_despite_unchanged_store() {
        check_nar_refresh(128, 64);
    }

    #[test]
    fn perf34_exact_custom_changes_do_not_refresh_unchanged_bloom_filters() {
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Bloom);
        let mut inventory = holdings(0..1000);
        inventory.custom.clear();
        publisher.update(inventory.clone());
        let mut ack = publisher.full().generation();
        for count in [300, 0] {
            inventory.custom = items(0..count);
            publisher.update(inventory.clone());
            let Some(HoldingsMessage::Delta {
                generation, delta, ..
            }) = publisher.message_for(ack)
            else {
                panic!("exact custom churn triggered an unnecessary full refresh");
            };
            assert_eq!(delta.custom_added.len() + delta.custom_removed.len(), 300);
            ack = generation;
        }
    }

    fn check_small_filter_growth(grow_nar: bool) {
        let inventory = |count| {
            let mut snapshot = holdings(0..1000);
            if grow_nar {
                snapshot.nar = holdings(0..count).nar;
            } else {
                snapshot.store = items(0..count);
            }
            snapshot
        };
        for encoding in [HoldingsEncoding::Exact, HoldingsEncoding::Bloom] {
            let mut publisher = HoldingsPublisher::new(encoding);
            publisher.update(inventory(0));
            let empty = publisher.full().generation();
            // Four additions fit even a minimum-size, one-word filter.
            publisher.update(inventory(4));
            assert!(matches!(
                publisher.message_for(empty),
                Some(HoldingsMessage::Delta { .. })
            ));
            let small = publisher.generation();
            publisher.update(inventory(24));
            for ack in [empty, small] {
                let message = publisher.message_for(ack).unwrap();
                match encoding {
                    HoldingsEncoding::Exact => {
                        assert!(matches!(message, HoldingsMessage::Delta { .. }))
                    }
                    HoldingsEncoding::Bloom => {
                        let HoldingsMessage::Full { store, nar, .. } = message else {
                            panic!("24 entries left in an initially empty one-word Bloom filter");
                        };
                        let filter = if grow_nar { nar } else { store };
                        let expected = if grow_nar {
                            inventory(24).nar
                        } else {
                            inventory(24).store
                        };
                        assert_eq!(filter, HoldingsSet::build(encoding, &expected));
                    }
                }
            }
        }
    }

    #[test]
    fn perf36_empty_store_filter_resizes_after_small_additions() {
        check_small_filter_growth(false);
    }

    #[test]
    fn perf36_empty_nar_filter_resizes_after_small_additions() {
        check_small_filter_growth(true);
    }

    struct FixedSource(Mutex<LocalHoldings>);
    impl HoldingsSource for FixedSource {
        fn holdings(&self) -> Option<LocalHoldings> {
            Some(self.0.lock().unwrap().clone())
        }
    }

    /// A source that does not know its holdings until `ready` is set.
    struct StartingSource {
        ready: std::sync::atomic::AtomicBool,
        held: LocalHoldings,
    }
    impl HoldingsSource for StartingSource {
        fn holdings(&self) -> Option<LocalHoldings> {
            self.ready
                .load(std::sync::atomic::Ordering::Acquire)
                .then(|| self.held.clone())
        }
    }

    fn node(seed: u8, confined: bool) -> crate::swarm::Node {
        crate::swarm::Node::start(
            crate::swarm::NodeConfig::new([seed; 32])
                .with_network_scope("lan-holdings-test")
                .with_lan_confinement(confined)
                .with_relay_server(false),
        )
        .expect("test node")
    }

    async fn wait_until(mut done: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("condition within 10 s");
    }

    #[tokio::test]
    async fn concurrent_holdings_pushes_survive_a_paused_accept_loop() {
        let receiver = node(155, true);
        let protocol = receiver.handle.lan_holdings_protocol().unwrap();
        let mut incoming = receiver.handle.accept_holdings(protocol.clone()).unwrap();
        receiver
            .handle
            .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .unwrap();
        let address = receiver.handle.listen_addrs().await.remove(0);
        let publishers = [node(156, true), node(157, true)];
        for publisher in &publishers {
            publisher.handle.dial(address.clone()).await.unwrap();
            wait_until(|| !publisher.handle.lan_connected_peers().is_empty()).await;
        }
        wait_until(|| receiver.handle.lan_connected_peers().len() == publishers.len()).await;

        let mut sends = Vec::new();
        for (publisher, hash) in publishers.iter().zip([HELD, LATER]) {
            let (peer, connection) = publisher.handle.lan_connected_peers()[0];
            sends.push(tokio::spawn(push_once(
                publisher.handle.metadata_control(),
                peer,
                connection,
                protocol.clone(),
                exact_store(vec![store_fingerprint(hash)]).encode(),
                None,
            )));
        }
        // Do not poll the receiver until both real streams have arrived. Neither
        // sender can finish successfully until the receiver writes its ACK.
        wait_until(|| {
            futures::Stream::size_hint(&incoming).0 >= 2
                || sends.iter().any(|send| send.is_finished())
        })
        .await;
        assert_eq!(
            futures::Stream::size_hint(&incoming).0,
            2,
            "a concurrent holdings push was dropped before the listener was polled"
        );

        let holdings = receiver.handle.lan_holdings();
        tokio::time::timeout(PUSH_TIMEOUT, async {
            for _ in &publishers {
                let (peer, connection, mut stream) = incoming.next().await.unwrap();
                assert!(
                    receiver
                        .handle
                        .metadata_connection_permitted(peer, connection)
                );
                let message = read_message(&mut stream).await.unwrap();
                let ack = holdings.apply(peer, message);
                stream.write_all(&ack.to_be_bytes()).await.unwrap();
                stream.close().await.unwrap();
            }
            for send in sends {
                assert_eq!(send.await.unwrap().unwrap(), 1);
            }
        })
        .await
        .expect("both publishers receive the first ACK");
        for (publisher, hash) in publishers.iter().zip([HELD, LATER]) {
            assert_eq!(
                holdings.may_hold_store(&publisher.peer_id, hash),
                Some(true)
            );
        }
    }

    #[tokio::test]
    async fn perf57_inbound_push_is_acked_while_local_snapshot_is_stalled() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;

        struct StalledSource {
            calls: AtomicUsize,
            release: Mutex<Option<mpsc::Receiver<()>>>,
        }
        impl HoldingsSource for StalledSource {
            fn holdings(&self) -> Option<LocalHoldings> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let first = self.release.lock().unwrap().take();
                if let Some(release) = first {
                    // Bound even the broken case where the sole runtime thread
                    // cannot poll the test until this synchronous call returns.
                    let _ = release.recv_timeout(Duration::from_secs(5));
                }
                None
            }
        }

        let receiver = node(158, true);
        let publisher = node(159, true);
        let (release, stalled) = mpsc::channel();
        let source = Arc::new(StalledSource {
            calls: AtomicUsize::new(0),
            release: Mutex::new(Some(stalled)),
        });
        let _task = receiver
            .handle
            .run_lan_holdings(Some((HoldingsEncoding::Exact, source.clone())))
            .unwrap();
        receiver
            .handle
            .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .unwrap();
        let address = receiver.handle.listen_addrs().await.remove(0);
        publisher.handle.dial(address).await.unwrap();
        wait_until(|| {
            source.calls.load(Ordering::SeqCst) != 0
                && !publisher.handle.lan_connected_peers().is_empty()
        })
        .await;
        let (peer, connection) = publisher.handle.lan_connected_peers()[0];
        let ack = push_once(
            publisher.handle.metadata_control(),
            peer,
            connection,
            publisher.handle.lan_holdings_protocol().unwrap(),
            exact_store(vec![store_fingerprint(HELD)]).encode(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(ack, 1);
        tokio::time::sleep(PUSH_TICK * 2).await;
        release
            .send(())
            .expect("snapshot watchdog expired before inbound ACK and subsequent ticks");
        assert_eq!(source.calls.load(Ordering::SeqCst), 1);
    }

    const HELD: &str = "0123456789abcdfghijklmnpqrsvwxyz";
    const LATER: &str = "zyxwvsrqpnmlkjihgfdcba9876543210";

    fn local(store_hashes: &[&str]) -> LocalHoldings {
        LocalHoldings {
            store: store_hashes.iter().map(|h| store_fingerprint(h)).collect(),
            nar: store_hashes
                .iter()
                .map(|h| nar_fingerprint(blake3::hash(h.as_bytes()).as_bytes()))
                .collect(),
            custom: BTreeSet::new(),
            store_quiet: false,
        }
    }

    /// Records every [`StoreGainObserver`] call, in order.
    #[derive(Default)]
    struct RecordingObserver {
        gained: Mutex<Vec<Vec<u64>>>,
        unknown: std::sync::atomic::AtomicUsize,
    }
    impl StoreGainObserver for RecordingObserver {
        fn store_gained(&self, added: &[u64]) {
            self.gained.lock().unwrap().push(added.to_vec());
        }
        fn store_gained_unknown(&self) {
            self.unknown
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn exact_store(items: Vec<u64>) -> HoldingsMessage {
        HoldingsMessage::Full {
            generation: 1,
            store_quiet: true,
            store: HoldingsSet::Exact(items),
            nar: HoldingsSet::Exact(Vec::new()),
            custom: HoldingsSet::Exact(Vec::new()),
        }
    }

    fn store_delta(base: u64, added: Vec<u64>, removed: Vec<u64>) -> HoldingsMessage {
        let wire = HoldingsMessage::Delta {
            base,
            generation: base + 1,
            store_quiet: true,
            delta: HoldingsDelta {
                store_added: added,
                store_removed: removed,
                ..Default::default()
            },
        }
        .encode();
        HoldingsMessage::decode(&wire).expect("well-framed delta")
    }

    #[test]
    fn perf07_tiny_deltas_preserve_the_unchanged_store_allocation() {
        let receiver = PeerHoldings::default();
        let peer = PeerId::random();
        assert_eq!(receiver.apply(peer, exact_store((0..131_072).collect())), 1);
        let observer = Arc::new(RecordingObserver::default());
        receiver.set_store_gain_observer(observer.clone());
        let store_address = || {
            let peers = receiver.peers.lock().unwrap();
            let HoldingsSet::Exact(items) = peers[&peer].store.as_ref() else {
                panic!("expected exact store")
            };
            assert_eq!(items.len(), 131_072);
            items.as_ptr()
        };
        let original = store_address();
        for base in 1..=2 {
            let bytes = HoldingsMessage::Delta {
                base,
                generation: base + 1,
                store_quiet: base == 2,
                delta: HoldingsDelta {
                    nar_added: if base == 2 { vec![42] } else { Vec::new() },
                    ..Default::default()
                },
            }
            .encode();
            assert_eq!(
                receiver.apply(peer, HoldingsMessage::decode(&bytes).unwrap()),
                base + 1
            );
            assert_eq!(
                store_address(),
                original,
                "unchanged store was copied at generation {base}"
            );
            let peers = receiver.peers.lock().unwrap();
            assert_eq!(peers[&peer].store_quiet, base == 2);
            assert_eq!(peers[&peer].nar.contains(42), base == 2);
        }
        assert!(observer.gained.lock().unwrap().is_empty());
    }

    #[test]
    fn security_sec20_cancelling_delta_cannot_trigger_global_invalidation() {
        let observer = Arc::new(RecordingObserver::default());
        let receiver = PeerHoldings::default();
        receiver.set_store_gain_observer(observer.clone());
        let peer = PeerId::random();
        assert_eq!(receiver.apply(peer, exact_store(Vec::new())), 1);
        // One more distinct item than PendingGains will retain before a full sweep.
        let cancelled: Vec<u64> = (0..65_537).collect();
        for base in 1..=2 {
            let frame = store_delta(base, cancelled.clone(), cancelled.clone());
            assert_eq!(receiver.apply(peer, frame), base + 1);
            assert_eq!(receiver.footprint(), (1, 0));
        }
        let gain = store_fingerprint(HELD);
        assert_eq!(receiver.apply(peer, store_delta(3, vec![gain], vec![])), 4);
        assert_eq!(receiver.may_hold_store(&peer, HELD), Some(true));
        let calls = observer.gained.lock().unwrap();
        assert_eq!(calls.len(), 1, "only the final real gain warrants a sweep");
        assert_eq!(calls[0], vec![gain]);
        assert_eq!(
            observer.unknown.load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }

    #[test]
    fn prop_security_sec20_exact_notifications_equal_net_gains() {
        use proptest::prelude::*;
        let list = || proptest::collection::vec(0u64..16, 0..32);
        prop_runner()
            .run(&(list(), list(), list()), |(old, added, removed)| {
                let initial: BTreeSet<_> = old.into_iter().collect();
                let mut expected = initial.clone();
                expected.extend(added.iter().copied());
                for item in &removed {
                    expected.remove(item);
                }
                let gains: Vec<_> = expected.difference(&initial).copied().collect();
                let peer = PeerId::random();
                let receiver = PeerHoldings::default();
                receiver.apply(peer, exact_store(initial.into_iter().collect()));
                let observer = Arc::new(RecordingObserver::default());
                receiver.set_store_gain_observer(observer.clone());
                prop_assert_eq!(receiver.apply(peer, store_delta(1, added, removed)), 2);
                let mut notified: Vec<_> = observer
                    .gained
                    .lock()
                    .unwrap()
                    .iter()
                    .flatten()
                    .copied()
                    .collect();
                notified.sort_unstable();
                prop_assert_eq!(notified, gains);
                prop_assert_eq!(
                    observer.unknown.load(std::sync::atomic::Ordering::Relaxed),
                    0
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn security_sec23_overlapping_deltas_obey_allocated_byte_ceilings() {
        // Count backing allocations directly, independently of footprint().
        let allocated = |set: &HoldingsSet| match set {
            HoldingsSet::Exact(v) | HoldingsSet::Bloom { words: v, .. } => {
                v.capacity() * size_of::<u64>()
            }
        };
        let limit = 64 * size_of::<u64>();
        let receiver = PeerHoldings::with_ceilings(limit, limit * 2);
        let peers = [PeerId::random(), PeerId::random()];
        let full: Vec<_> = (0..64).collect();
        for peer in peers {
            assert_eq!(receiver.apply(peer, exact_store(full.clone())), 1);
            for base in 1..=4 {
                let frame = if base % 2 == 0 {
                    store_delta(base, (64..128).collect(), (64..128).collect())
                } else {
                    store_delta(base, full.clone(), vec![])
                };
                assert_eq!(receiver.apply(peer, frame), base + 1);
            }
            assert_eq!(receiver.apply(peer, store_delta(5, vec![99], vec![])), 0);
            let states = receiver.peers.lock().unwrap();
            assert_eq!(states[&peer].generation, 5);
            assert_eq!(*states[&peer].store, HoldingsSet::Exact(full.clone()));
        }
        let states = receiver.peers.lock().unwrap();
        let sizes: Vec<_> = states
            .values()
            .map(|state| allocated(&state.store) + allocated(&state.nar) + allocated(&state.custom))
            .collect();
        assert!(
            sizes.iter().all(|&size| size <= limit) && sizes.iter().sum::<usize>() <= limit * 2,
            "allocated {sizes:?} bytes, per-peer limit {limit}, aggregate limit {}",
            limit * 2
        );
    }

    /// An accepted push that GAINS store fingerprints names them to the observer: a
    /// first exact full set is all gained (nothing was known before), a delta names
    /// only its adds, and nothing fires for a push that adds no store item (a nar
    /// delta, a keepalive, a refusal, or a re-acked base). Without this bite a peer
    /// could admit a path and a consumer's cached "no peer holds it" would survive.
    #[test]
    fn a_store_gain_is_reported_to_the_observer_exactly() {
        let observer = Arc::new(RecordingObserver::default());
        let receiver = PeerHoldings::default();
        receiver.set_store_gain_observer(observer.clone());
        let peer = PeerId::random();

        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        publisher.update(local(&[HELD]));
        let ack = receiver.apply(peer, publisher.full());
        assert_eq!(
            observer.gained.lock().unwrap().clone(),
            vec![vec![store_fingerprint(HELD)]],
            "the first full set is entirely gained"
        );

        // A delta that adds no store path (here only the custom bit) gains nothing: no
        // call.
        let mut custom_only = local(&[HELD]);
        custom_only.custom.insert(store_fingerprint(HELD));
        publisher.update(custom_only);
        let ack = receiver.apply(peer, publisher.message_for(ack).unwrap());
        assert_eq!(observer.gained.lock().unwrap().len(), 1);

        // A delta adding a store path names exactly that fingerprint.
        publisher.update(local(&[HELD, LATER]));
        let ack = receiver.apply(peer, publisher.message_for(ack).unwrap());
        assert_eq!(
            observer.gained.lock().unwrap().clone(),
            vec![
                vec![store_fingerprint(HELD)],
                vec![store_fingerprint(LATER)],
            ],
            "the delta gains only the added path"
        );

        // A keepalive (an empty delta at the current base) changes nothing: no call.
        assert_eq!(receiver.apply(peer, publisher.keepalive()), ack);
        assert_eq!(observer.gained.lock().unwrap().len(), 2);

        // A refused push (over the per-peer ceiling) applies nothing: no call.
        let tight = PeerHoldings::with_ceilings(8, 16);
        tight.set_store_gain_observer(observer.clone());
        let mut big = HoldingsPublisher::new(HoldingsEncoding::Exact);
        big.update(local(&[HELD, LATER]));
        big.update(holdings(0..100));
        assert_eq!(tight.apply(peer, big.full()), 0);
        assert_eq!(
            observer.gained.lock().unwrap().len(),
            2,
            "a refusal gains nothing"
        );
    }

    /// A Bloom FULL set cannot be enumerated: the observer is told the gain is
    /// unknown, so a consumer drops every cached absence rather than miss a gain.
    #[test]
    fn a_bloom_full_set_reports_an_unknown_gain() {
        let observer = Arc::new(RecordingObserver::default());
        let receiver = PeerHoldings::default();
        receiver.set_store_gain_observer(observer.clone());
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Bloom);
        publisher.update(local(&[HELD]));
        receiver.apply(PeerId::random(), publisher.full());
        assert_eq!(
            observer.unknown.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "a Bloom full set's additions are not enumerable"
        );
        assert!(observer.gained.lock().unwrap().is_empty());
    }

    /// TASK-341: the custom bit follows full sets and deltas; a peer that never pushed
    /// answers `None` (the caller treats it as custom).
    #[test]
    fn prop_security_sec03_replayed_bloom_is_idempotent() {
        use proptest::prelude::*;
        prop_runner()
            .run(&(1usize..64, 1usize..16), |(items, repeats)| {
                let observer = Arc::new(RecordingObserver::default());
                let receiver = PeerHoldings::default();
                receiver.set_store_gain_observer(observer.clone());
                let peer = PeerId::random();
                let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Bloom);
                publisher.update(holdings(0..items as u64));
                let bytes = publisher.full().encode();
                for _ in 0..=repeats {
                    receiver.apply(peer, HoldingsMessage::decode(&bytes).unwrap());
                }
                prop_assert_eq!(
                    observer.unknown.load(std::sync::atomic::Ordering::Relaxed),
                    1
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn custom_bit_follows_full_and_delta() {
        let peer = PeerId::random();
        let receiver = PeerHoldings::default();
        assert_eq!(receiver.may_be_custom(&peer, HELD), None);
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        let mut snapshot = local(&[HELD, LATER]);
        snapshot.custom.insert(store_fingerprint(LATER));
        publisher.update(snapshot.clone());
        let ack = receiver.apply(peer, publisher.full());
        assert_eq!(receiver.may_be_custom(&peer, HELD), Some(false));
        assert_eq!(receiver.may_be_custom(&peer, LATER), Some(true));
        snapshot.custom.clear();
        snapshot.custom.insert(store_fingerprint(HELD));
        publisher.update(snapshot);
        let delta = publisher.message_for(ack).unwrap();
        assert!(matches!(delta, HoldingsMessage::Delta { .. }));
        receiver.apply(peer, HoldingsMessage::decode(&delta.encode()).unwrap());
        assert_eq!(receiver.may_be_custom(&peer, HELD), Some(true));
        assert_eq!(receiver.may_be_custom(&peer, LATER), Some(false));
    }

    thread_local! {
        pub(super) static PAUSE_MERGE: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::Cell::new(None) };
    }

    #[test]
    fn perf29_unsigned_delta_does_not_stall_unrelated_privacy_reads() {
        use std::sync::mpsc::channel;

        let receiver = Arc::new(PeerHoldings::default());
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        let mut custom = local(&[HELD]);
        custom.custom.insert(store_fingerprint(HELD));
        publisher.update(custom);
        receiver.apply_inner(PeerId::random(), publisher.full(), true);
        assert!(receiver.known_custom_store(HELD));

        let peer = PeerId::random();
        let mut remote = HoldingsPublisher::new(HoldingsEncoding::Exact);
        remote.update(local(&[LATER]));
        let base = receiver.apply(peer, remote.full());
        let delta = HoldingsMessage::Delta {
            base,
            generation: base + 1,
            store_quiet: false,
            delta: HoldingsDelta {
                store_added: (0..4096).rev().collect(),
                store_removed: vec![store_fingerprint(LATER)],
                ..Default::default()
            },
        };
        let message = HoldingsMessage::decode(&delta.encode()).unwrap();

        // Freeze work on the unsigned frame independently of CPU speed.
        // The watchdog bounds a broken implementation even on panic.
        let (entered, paused) = channel();
        let (release, resume) = channel();
        let writer = receiver.clone();
        let update = std::thread::spawn(move || {
            PAUSE_MERGE.set(Some(Box::new(move || {
                entered.send(()).unwrap();
                resume.recv_timeout(Duration::from_secs(10)).unwrap();
            })));
            writer.apply(peer, message)
        });
        paused.recv_timeout(Duration::from_secs(5)).unwrap();
        let (send, read) = channel();
        let reader = receiver.clone();
        let lookup = std::thread::spawn(move || {
            send.send(reader.known_custom_store(HELD)).unwrap();
        });
        let result = read.recv_timeout(Duration::from_secs(2));
        release.send(()).unwrap();
        assert_eq!(update.join().unwrap(), base + 1);
        lookup.join().unwrap();
        assert_eq!(receiver.may_hold_store(&peer, LATER), Some(false));
        assert_eq!(
            result,
            Ok(true),
            "privacy read blocked behind another peer's merge"
        );
    }

    #[test]
    fn perf29_staged_delta_rechecks_disconnect_authentication_and_aggregate() {
        use std::sync::mpsc::channel;

        for scenario in ["disconnect", "authenticate", "capacity"] {
            let receiver = Arc::new(PeerHoldings::with_ceilings(16, 16));
            let peer = PeerId::random();
            assert_eq!(receiver.apply(peer, exact_store(vec![1])), 1);
            let observer = Arc::new(RecordingObserver::default());
            receiver.set_store_gain_observer(observer.clone());
            let (entered, paused) = channel();
            let (release, resume) = channel();
            let writer = receiver.clone();
            let update = std::thread::spawn(move || {
                PAUSE_MERGE.set(Some(Box::new(move || {
                    entered.send(()).unwrap();
                    resume.recv_timeout(Duration::from_secs(10)).unwrap();
                })));
                writer.apply(peer, store_delta(1, vec![2], vec![]))
            });
            paused.recv_timeout(Duration::from_secs(5)).unwrap();
            match scenario {
                "disconnect" => receiver.retain(|_| false),
                "authenticate" => {
                    assert_eq!(receiver.apply_inner(peer, exact_store(vec![1]), true), 1)
                }
                "capacity" => assert_eq!(receiver.apply(PeerId::random(), exact_store(vec![3])), 1),
                _ => unreachable!(),
            }
            release.send(()).unwrap();
            assert_eq!(update.join().unwrap(), 0, "{scenario}");
            assert_eq!(
                receiver.generation(&peer),
                (scenario != "disconnect").then_some(1)
            );
            if scenario == "authenticate" {
                assert_eq!(receiver.apply(peer, exact_store(vec![2])), 0);
            }
            assert!(receiver.footprint().1 <= 16);
            assert!(
                !observer
                    .gained
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|g| g.contains(&2))
            );
        }
    }

    #[test]
    fn only_a_certified_holder_can_classify_custom() {
        let receiver = PeerHoldings::default();
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        let mut custom_holder = local(&[HELD]);
        custom_holder.custom.insert(store_fingerprint(HELD));
        publisher.update(custom_holder);
        receiver.apply(PeerId::random(), publisher.full());
        assert!(!receiver.known_custom_store(HELD));
        receiver.apply_inner(PeerId::random(), publisher.full(), true);
        assert!(receiver.known_custom_store(HELD));
        assert!(!receiver.known_custom_store(LATER));
        publisher.update(local(&[HELD]));
        receiver.apply(PeerId::random(), publisher.full());
        assert!(receiver.known_custom_store(HELD));
        // The never-pushed peer (None) has no say: the custom holder alone still counts.
        assert_eq!(receiver.may_be_custom(&PeerId::random(), HELD), None);
    }

    /// store_quiet follows full sets, deltas and keepalives; a peer that never pushed
    /// answers `None` (the caller asks, never trusting an unknown freshness).
    #[test]
    fn store_quiet_follows_full_delta_and_keepalive() {
        let peer = PeerId::random();
        let receiver = PeerHoldings::default();
        assert_eq!(receiver.store_quiet(&peer), None);
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        let mut snapshot = local(&[HELD]);
        snapshot.store_quiet = true;
        publisher.update(snapshot.clone());
        let ack = receiver.apply(peer, publisher.full());
        assert_eq!(receiver.store_quiet(&peer), Some(true));
        assert_eq!(receiver.may_hold_store(&peer, HELD), Some(true));
        // The store changes (a build started): the flip travels on the next delta.
        snapshot.store_quiet = false;
        publisher.update(snapshot);
        let delta = publisher.message_for(ack).unwrap();
        receiver.apply(peer, HoldingsMessage::decode(&delta.encode()).unwrap());
        assert_eq!(receiver.store_quiet(&peer), Some(false));
        // A keepalive (the empty in-sync probe) still carries the current bit.
        receiver.apply(peer, publisher.keepalive());
        assert_eq!(receiver.store_quiet(&peer), Some(false));
    }

    /// A quiet flip with unchanged sets is pushed as an EMPTY delta, so a receiver
    /// learns the sender's store freshness within one push tick instead of at the
    /// 10 s keepalive: without it a store that just went quiet would keep every
    /// consumer asking until the keepalive landed.
    #[test]
    fn a_store_quiet_flip_is_pushed_as_an_empty_delta() {
        let peer = PeerId::random();
        let receiver = PeerHoldings::default();
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        publisher.update(local(&[HELD]));
        let ack = receiver.apply(peer, publisher.full());
        assert_eq!(receiver.store_quiet(&peer), Some(false));
        let mut quiet = local(&[HELD]);
        quiet.store_quiet = true;
        assert!(publisher.update(quiet), "the flip must count as a change");
        let message = publisher.message_for(ack).unwrap();
        let HoldingsMessage::Delta {
            delta,
            store_quiet,
            base,
            generation,
        } = &message
        else {
            panic!("a quiet flip pushes a delta, not a full set");
        };
        assert!(*store_quiet);
        assert_eq!(*base, ack);
        assert!(*generation > *base);
        assert!(
            delta.store_added.is_empty()
                && delta.store_removed.is_empty()
                && delta.nar_added.is_empty()
                && delta.nar_removed.is_empty()
                && delta.custom_added.is_empty()
                && delta.custom_removed.is_empty(),
            "the sets did not move"
        );
        receiver.apply(peer, HoldingsMessage::decode(&message.encode()).unwrap());
        assert_eq!(receiver.store_quiet(&peer), Some(true));
        // An unchanged quiet snapshot pushes nothing more: in sync.
        assert!(publisher.message_for(publisher.generation()).is_none());
    }

    /// A pre-store_quiet version 2 push (no quiet byte) still decodes, with
    /// store_quiet false: a legacy peer is routed by its sets but never trusted for
    /// absence, and a version 3 byte stream stays rejectable only for truly unknown
    /// versions.
    #[test]
    fn a_legacy_version_2_push_decodes_not_quiet() {
        let full = HoldingsMessage::Full {
            generation: 1,
            store_quiet: true,
            store: HoldingsSet::Exact(vec![store_fingerprint(HELD)]),
            nar: HoldingsSet::Exact(Vec::new()),
            custom: HoldingsSet::Exact(Vec::new()),
        };
        let v3 = full.encode();
        // v3 := version kind generation quiet body; v2 is the same without the quiet byte.
        let mut v2 = Vec::with_capacity(v3.len() - 1);
        v2.push(2);
        v2.extend_from_slice(&v3[1..10]);
        v2.extend_from_slice(&v3[11..]);
        let decoded = HoldingsMessage::decode(&v2).expect("version 2 is accepted");
        assert_eq!(decoded.generation(), 1);
        let peer = PeerId::random();
        let receiver = PeerHoldings::default();
        receiver.apply(peer, decoded);
        assert_eq!(receiver.store_quiet(&peer), Some(false));
        assert_eq!(receiver.may_hold_store(&peer, HELD), Some(true));
    }

    #[test]
    fn security_sec62_limits_headers_and_bodies_and_releases_leases() {
        let slots = ReceiveSlots::new(true);
        let peer = PeerId::random();
        let first = slots.begin(peer).unwrap();
        assert!(slots.begin(peer).is_none());
        let headers: Vec<_> = (1..MAX_HOLDINGS_RECEIVES)
            .map(|_| slots.begin(PeerId::random()).unwrap())
            .collect();
        assert!(slots.begin(PeerId::random()).is_none());
        drop(headers);
        let mut active = vec![first.body(false).unwrap()];
        assert!(slots.begin(peer).is_none());
        for _ in 1..MAX_HOLDINGS_BODIES - 1 {
            active.push(slots.begin(PeerId::random()).unwrap().body(false).unwrap());
        }
        let next = PeerId::random();
        assert!(slots.begin(next).unwrap().body(false).is_none());
        active.push(slots.begin(next).unwrap().body(true).unwrap());
        assert!(slots.begin(PeerId::random()).unwrap().body(true).is_none());
        drop(active);
        assert!(slots.begin(peer).unwrap().body(false).is_some());
        assert_eq!(slots.bodies.available_permits(), MAX_HOLDINGS_BODIES);
        assert_eq!(slots.hints.available_permits(), MAX_HOLDINGS_BODIES - 1);
        assert_eq!(
            ReceiveSlots::new(false).hints.available_permits(),
            MAX_HOLDINGS_BODIES
        );
    }

    async fn stalled_holdings_pushes(identities: u8) {
        use ed25519_dalek::{Signer, SigningKey};
        let receiver = node(211, true);
        let producer = node(212, true);
        let signer = SigningKey::from_bytes(&[22; 32]);
        let key = signer.verifying_key().to_bytes();
        let mut proof = [0; 96];
        proof[..32].copy_from_slice(&key);
        proof[32..].copy_from_slice(
            &signer
                .sign(&holdings_certificate_message(producer.peer_id))
                .to_bytes(),
        );
        let _task = receiver
            .handle
            .run_certified_lan_holdings(None, None, vec![key])
            .unwrap();
        receiver
            .handle
            .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .unwrap();
        let address = receiver.handle.listen_addrs().await.remove(0);
        let attackers: Vec<_> = (0..identities).map(|id| node(213 + id, true)).collect();
        for client in attackers.iter().chain([&producer]) {
            client.handle.dial(address.clone()).await.unwrap();
            wait_until(|| !client.handle.lan_connected_peers().is_empty()).await;
        }
        wait_until(|| receiver.handle.lan_connected_peers().len() == attackers.len() + 1).await;
        let plain = producer.handle.lan_holdings_protocol().unwrap();
        let signed = StreamProtocol::try_from_owned(format!("{plain}/certified/1")).unwrap();
        let mut stalled = Vec::new();
        for (i, client) in attackers.iter().cycle().take(4).enumerate() {
            let (peer, connection) = client.handle.lan_connected_peers()[0];
            let protocol = if i < 2 { plain.clone() } else { signed.clone() };
            let mut stream = client
                .handle
                .metadata_control()
                .open_stream_on_connection(peer, connection, protocol)
                .await
                .unwrap();
            // Partial length, incomplete proof, and a valid proof replayed
            // from the wrong PeerId followed by an incomplete length.
            let prefix: &[u8] = match i {
                2 => &proof[..8],
                3 => &proof,
                _ => &[0],
            };
            if stream.write_all(prefix).await.is_ok() {
                let _ = stream.flush().await;
            }
            stalled.push(stream);
        }
        // Give the receiver a tick to accept the partial streams before
        // dialing the producer on its independent connection.
        tokio::time::sleep(PUSH_TICK).await;
        let mut inventory = local(&[HELD]);
        inventory.custom.insert(store_fingerprint(HELD));
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        publisher.update(inventory);
        let (peer, connection) = producer.handle.lan_connected_peers()[0];
        let ack = push_once(
            producer.handle.metadata_control(),
            peer,
            connection,
            signed,
            publisher.full().encode(),
            Some(proof),
        )
        .await
        .expect("stalled peers crowded out a certified push");
        assert_eq!(ack, publisher.generation());
        assert!(receiver.handle.lan_holdings().known_custom_store(HELD));
        drop(stalled);
    }

    #[tokio::test]
    async fn security_sec62_one_identity_cannot_monopolize_holdings_streams() {
        tokio::time::timeout(PUSH_TIMEOUT, stalled_holdings_pushes(1))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn security_sec62_unsigned_and_forged_streams_leave_certified_capacity() {
        tokio::time::timeout(PUSH_TIMEOUT, stalled_holdings_pushes(4))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn security_sec10_zero_ack_must_back_off_full_snapshots() {
        let publisher = node(201, true);
        let consumer = node(202, true);
        publisher
            .handle
            .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .unwrap();
        let address = publisher.handle.listen_addrs().await.remove(0);
        let source = Arc::new(FixedSource(Mutex::new(holdings(0..128))));
        let protocol = consumer.handle.lan_holdings_protocol().unwrap();
        let mut incoming = consumer.handle.metadata_control().accept(protocol).unwrap();
        let _push = publisher
            .handle
            .run_lan_holdings(Some((HoldingsEncoding::Exact, source)))
            .unwrap();
        consumer.handle.dial(address).await.unwrap();

        // Start measuring only once a full snapshot has actually arrived.
        let mut copies = 0;
        let mut deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let Ok(item) = tokio::time::timeout_at(deadline, incoming.next()).await else {
                break;
            };
            let (_, _, mut stream) = item.expect("holdings receiver closed");
            let message = tokio::time::timeout(PUSH_TIMEOUT, read_message(&mut stream))
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(message, HoldingsMessage::Full { .. }));
            if copies == 0 {
                deadline = tokio::time::Instant::now() + PUSH_TICK * 6;
            }
            copies += 1;
            stream.write_all(&0u64.to_be_bytes()).await.unwrap();
            stream.close().await.unwrap();
        }
        assert!(copies > 0, "missing initial snapshot");
        assert!(
            copies <= 3,
            "{copies} full copies in six ticks despite repeated refusals"
        );
    }

    #[tokio::test]
    async fn a_consumer_can_install_holdings_after_its_bootstrap_connection() {
        let publisher = node(191, true);
        let consumer = node(192, true);
        publisher
            .handle
            .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .unwrap();
        let address = publisher.handle.listen_addrs().await.remove(0);
        let source = Arc::new(FixedSource(Mutex::new(LocalHoldings::default())));
        let _push = publisher
            .handle
            .run_lan_holdings(Some((HoldingsEncoding::Exact, source)))
            .unwrap();
        consumer.handle.dial(address).await.unwrap();
        wait_until(|| !publisher.handle.lan_connected_peers().is_empty()).await;
        // The builder connects before the daemon installs the receive loop.
        tokio::time::sleep(PUSH_TICK * 4).await;
        let _accept = consumer.handle.run_lan_holdings(None).unwrap();
        wait_until(|| {
            consumer
                .handle
                .lan_holdings()
                .generation(&publisher.peer_id)
                .is_some()
        })
        .await;
    }

    #[tokio::test]
    async fn perf03_no_snapshot_walks_until_a_peer_connects() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Counted(AtomicUsize);
        impl HoldingsSource for Counted {
            fn holdings(&self) -> Option<LocalHoldings> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Some(local(&[HELD]))
            }
        }
        let publisher = node(201, true);
        let source = Arc::new(Counted(AtomicUsize::new(0)));
        let _task = publisher
            .handle
            .run_lan_holdings(Some((HoldingsEncoding::Exact, source.clone())))
            .unwrap();
        tokio::time::sleep(PUSH_TICK * 3).await;
        let idle = source.0.load(Ordering::Relaxed);
        publisher
            .handle
            .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .unwrap();
        let address = publisher.handle.listen_addrs().await.remove(0);
        let consumer = node(202, true);
        let _accept = consumer.handle.run_lan_holdings(None).unwrap();
        consumer.handle.dial(address).await.unwrap();
        wait_until(|| {
            consumer
                .handle
                .lan_holdings()
                .may_hold_store(&publisher.peer_id, HELD)
                == Some(true)
        })
        .await;
        assert_eq!(idle, 0, "disconnected publisher polled the snapshot source");
    }

    /// Two LAN-confined lan-share nodes: the publisher's full set and then its delta reach
    /// the consumer, which answers membership locally.
    #[tokio::test]
    async fn lan_confined_nodes_exchange_full_holdings_then_deltas() {
        for encoding in [HoldingsEncoding::Exact, HoldingsEncoding::Bloom] {
            let publisher = node(141, true);
            let consumer = node(142, true);
            publisher
                .handle
                .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
                .await
                .unwrap();
            let address = publisher.handle.listen_addrs().await.remove(0);
            let source = Arc::new(FixedSource(Mutex::new(local(&[HELD]))));
            let _push = publisher
                .handle
                .run_lan_holdings(Some((encoding, source.clone() as Arc<dyn HoldingsSource>)))
                .unwrap();
            let _accept = consumer.handle.run_lan_holdings(None).unwrap();
            consumer.handle.dial(address).await.unwrap();
            let peer = publisher.peer_id;
            let holdings = consumer.handle.lan_holdings().clone();
            wait_until(|| holdings.may_hold_store(&peer, HELD) == Some(true)).await;
            assert_eq!(holdings.may_hold_store(&peer, LATER), Some(false));
            *source.0.lock().unwrap() = local(&[HELD, LATER]);
            wait_until(|| holdings.may_hold_store(&peer, LATER) == Some(true)).await;
            let nar = blake3::hash(LATER.as_bytes());
            assert_eq!(holdings.may_hold_nar(&peer, nar.as_bytes()), Some(true));
        }
    }

    /// A node still starting publishes nothing: its peer answers "unknown" (`None`, ask the
    /// directory), never "does not hold" from a set that is not complete yet.
    #[tokio::test]
    async fn a_starting_node_pushes_no_holdings_until_it_knows_them() {
        let publisher = node(144, true);
        let consumer = node(145, true);
        publisher
            .handle
            .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .unwrap();
        let address = publisher.handle.listen_addrs().await.remove(0);
        let source = Arc::new(StartingSource {
            ready: std::sync::atomic::AtomicBool::new(false),
            held: local(&[HELD]),
        });
        let _push = publisher
            .handle
            .run_lan_holdings(Some((
                HoldingsEncoding::Exact,
                source.clone() as Arc<dyn HoldingsSource>,
            )))
            .unwrap();
        let _accept = consumer.handle.run_lan_holdings(None).unwrap();
        consumer.handle.dial(address).await.unwrap();
        let peer = publisher.peer_id;
        let holdings = consumer.handle.lan_holdings().clone();
        wait_until(|| !consumer.handle.lan_connected_peers().is_empty()).await;
        // Several push ticks pass with the source not ready: nothing is claimed.
        tokio::time::sleep(PUSH_TICK * 5).await;
        assert_eq!(holdings.may_hold_store(&peer, HELD), None);
        source
            .ready
            .store(true, std::sync::atomic::Ordering::Release);
        wait_until(|| holdings.may_hold_store(&peer, HELD) == Some(true)).await;
    }

    /// Public-share keeps the no-enumeration rule: a node without LAN confinement can neither
    /// run the exchange nor accept a list, and a lan-share node's push to it is refused.
    #[tokio::test]
    async fn public_share_never_sends_or_accepts_a_holdings_list() {
        let public = node(143, false);
        let refused = public.handle.run_lan_holdings(Some((
            HoldingsEncoding::Exact,
            Arc::new(FixedSource(Mutex::new(local(&[HELD])))) as Arc<dyn HoldingsSource>,
        )));
        assert!(matches!(refused, Err(why) if why.contains("LAN confinement")));
        assert!(public.handle.run_lan_holdings(None).is_err());
        assert!(public.handle.lan_connected_peers().is_empty());

        // A lan-share node connected to the public node: its push cannot land.
        let lan = node(144, true);
        lan.handle
            .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .unwrap();
        let address = lan.handle.listen_addrs().await.remove(0);
        let _push = lan
            .handle
            .run_lan_holdings(Some((
                HoldingsEncoding::Exact,
                Arc::new(FixedSource(Mutex::new(local(&[HELD])))) as Arc<dyn HoldingsSource>,
            )))
            .unwrap();
        let _ = public.handle.dial(address).await;
        let public_peer = public.peer_id;
        wait_until(|| {
            lan.handle
                .lan_connected_peers()
                .iter()
                .any(|(p, _)| *p == public_peer)
        })
        .await;
        tokio::time::sleep(PUSH_TICK * 5).await;
        assert_eq!(public.handle.lan_holdings().footprint(), (0, 0));
        assert_eq!(public.handle.lan_holdings().generation(&lan.peer_id), None);
    }

    #[test]
    fn peer_cap_refuses_one_more_peer() {
        let receiver = PeerHoldings::default();
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        publisher.update(holdings(0..3));
        for _ in 0..MAX_HOLDINGS_PEERS {
            assert_ne!(receiver.apply(PeerId::random(), publisher.full()), 0);
        }
        assert_eq!(receiver.apply(PeerId::random(), publisher.full()), 0);
    }

    fn full_with(store: Vec<u64>) -> HoldingsMessage {
        HoldingsMessage::Full {
            generation: 1,
            store_quiet: false,
            store: HoldingsSet::Exact(store),
            nar: HoldingsSet::Exact(Vec::new()),
            custom: HoldingsSet::Exact(Vec::new()),
        }
    }

    #[test]
    fn security_sec60_only_a_valid_fitting_certificate_can_replace_an_unsigned_peer() {
        use ed25519_dalek::{Signer, SigningKey};

        let total = 8 * MAX_HOLDINGS_PEERS;
        let receiver = PeerHoldings::with_ceilings(16, total);
        let signed: Vec<_> = (1..MAX_HOLDINGS_PEERS).map(|_| PeerId::random()).collect();
        for &peer in &signed {
            assert_eq!(receiver.apply_inner(peer, full_with(vec![1]), true), 1);
        }
        let keyless = PeerId::random();
        assert_eq!(receiver.apply(keyless, full_with(vec![2])), 1);
        let observer = Arc::new(RecordingObserver::default());
        receiver.set_store_gain_observer(observer.clone());
        let producer = PeerId::random();
        let signer = SigningKey::from_bytes(&[54; 32]);
        let trusted = [signer.verifying_key().to_bytes()];
        let mut proof = [0; 96];
        proof[..32].copy_from_slice(&trusted[0]);
        proof[32..].copy_from_slice(
            &signer
                .sign(&holdings_certificate_message(producer))
                .to_bytes(),
        );
        let mut forged = proof;
        forged[95] ^= 1;
        // Even the wire path, which treats bad certificates as ordinary
        // unsigned hints, cannot dislodge a peer with a bogus proof.
        assert_eq!(
            receiver.apply_inner(
                producer,
                full_with(vec![3]),
                certified(producer, &forged, &trusted)
            ),
            0
        );
        assert_eq!(
            receiver.apply_certified(producer, full_with(vec![3]), &proof, &[]),
            0
        );
        // Fits per peer, but even replacing the unsigned peer cannot make
        // enough aggregate room. Rejection must preserve the whole table.
        assert_eq!(
            receiver.apply_certified(producer, full_with(vec![3, 4]), &proof, &trusted),
            0
        );
        assert_eq!(receiver.generation(&keyless), Some(1));
        assert_eq!(receiver.generation(&producer), None);
        assert_eq!(receiver.footprint(), (MAX_HOLDINGS_PEERS, total));
        assert!(observer.gained.lock().unwrap().is_empty());

        assert_eq!(
            receiver.apply_certified(producer, full_with(vec![3]), &proof, &trusted),
            1
        );
        assert_eq!(receiver.generation(&keyless), None);
        assert_eq!(
            receiver.apply_inner(PeerId::random(), full_with(vec![5]), true),
            0
        );
        assert_eq!(receiver.generation(&producer), Some(1));
        for peer in signed {
            assert_eq!(receiver.generation(&peer), Some(1));
        }
        assert_eq!(receiver.footprint(), (MAX_HOLDINGS_PEERS, total));
        assert_eq!(*observer.gained.lock().unwrap(), vec![vec![3]]);
    }

    /// Count of exact 8-byte fingerprints guaranteed to exceed
    /// [`MAX_HOLDINGS_BYTES_PER_PEER`] while staying well under [`MAX_HOLDINGS_MESSAGE`].
    const OVER_PEER_CEILING_ITEMS: u64 = (MAX_HOLDINGS_BYTES_PER_PEER / 8 + 10_000) as u64;

    /// A sequence of individually valid full sets — each far under the message bound —
    /// cannot park more than the per-peer ceiling in the receiver: past the ceiling the
    /// push is refused whole (ack 0, nothing stored).
    #[test]
    fn full_sets_past_the_per_peer_ceiling_are_refused_whole() {
        let receiver = PeerHoldings::default();
        let peer = PeerId::random();
        for generation in 1u64..=3 {
            let start = OVER_PEER_CEILING_ITEMS * generation;
            let message = HoldingsMessage::Full {
                generation,
                store_quiet: false,
                store: HoldingsSet::Exact(
                    items(start..start + OVER_PEER_CEILING_ITEMS)
                        .into_iter()
                        .collect(),
                ),
                nar: HoldingsSet::Exact(Vec::new()),
                custom: HoldingsSet::Exact(Vec::new()),
            };
            assert!(message.encode().len() <= MAX_HOLDINGS_MESSAGE);
            assert_eq!(receiver.apply(peer, message), 0);
            assert!(receiver.footprint().1 <= MAX_HOLDINGS_BYTES_PER_PEER);
        }
        assert_eq!(receiver.footprint(), (0, 0));
    }

    /// Deltas merge transactionally: individually valid deltas whose merged result would
    /// pass the per-peer ceiling are refused whole at that point, leaving the receiver at
    /// its last accepted generation, under the ceiling, never half-applied.
    #[test]
    fn deltas_past_the_per_peer_ceiling_are_refused_whole() {
        let receiver = PeerHoldings::default();
        let peer = PeerId::random();
        let mut live: BTreeSet<u64> = items(0..100);
        let mut acked = receiver.apply(
            peer,
            HoldingsMessage::Full {
                generation: 1,
                store_quiet: false,
                store: HoldingsSet::Exact(live.iter().copied().collect()),
                nar: HoldingsSet::Exact(Vec::new()),
                custom: HoldingsSet::Exact(Vec::new()),
            },
        );
        assert_eq!(acked, 1);
        let mut next = 100u64;
        let mut refused = false;
        for generation in 2u64..10 {
            let added: Vec<u64> = items(next..next + 150_000).into_iter().collect();
            next += 150_000;
            let ack = receiver.apply(
                peer,
                HoldingsMessage::Delta {
                    base: acked,
                    generation,
                    store_quiet: false,
                    delta: HoldingsDelta {
                        store_added: added.clone(),
                        ..Default::default()
                    },
                },
            );
            if ack == 0 {
                refused = true;
                // The receiver keeps exactly its last accepted set, not a partial merge.
                let state = receiver.peers.lock().unwrap().get(&peer).cloned().unwrap();
                assert_eq!(
                    *state.store,
                    HoldingsSet::Exact(live.iter().copied().collect())
                );
                assert_eq!(state.generation, acked);
                break;
            }
            live.extend(added);
            acked = ack;
        }
        assert!(refused, "the per-peer ceiling must engage");
        let (peers, bytes) = receiver.footprint();
        assert_eq!(peers, 1);
        assert_eq!(bytes, live.len() * 8);
        assert!(bytes <= MAX_HOLDINGS_BYTES_PER_PEER);
    }

    /// Many peers each pushing a large set keep the receiver's aggregate footprint under
    /// the total ceiling; sets past the per-peer ceiling are refused for each of them.
    /// Small explicit ceilings keep the test light; the shipped ones are
    /// [`MAX_HOLDINGS_BYTES_PER_PEER`] and [`MAX_HOLDINGS_BYTES_TOTAL`].
    #[test]
    fn the_aggregate_ceiling_binds_across_peers() {
        let per_peer = 16_384 * 8;
        let receiver = PeerHoldings::with_ceilings(per_peer, per_peer * MAX_HOLDINGS_PEERS);
        // Just under the per-peer ceiling, so every peer is accepted.
        let near: Vec<u64> = items(0..15_000).into_iter().collect();
        let mut peers = Vec::new();
        for _ in 0..MAX_HOLDINGS_PEERS {
            let peer = PeerId::random();
            assert_ne!(receiver.apply(peer, full_with(near.clone())), 0);
            peers.push(peer);
        }
        let (count, bytes) = receiver.footprint();
        assert_eq!(count, MAX_HOLDINGS_PEERS);
        assert!(bytes <= MAX_HOLDINGS_BYTES_TOTAL, "{bytes}");
        // A set past the per-peer ceiling is refused for each of them, so the aggregate
        // cannot grow past it either.
        let over: Vec<u64> = items(1_000_000..1_020_000).into_iter().collect();
        for peer in &peers {
            assert_eq!(receiver.apply(*peer, full_with(over.clone())), 0);
            assert!(receiver.footprint().1 <= MAX_HOLDINGS_BYTES_TOTAL);
        }
    }

    /// The aggregate ceiling itself refuses (belt over the per-peer bound): with a small
    /// total, a second peer's push is refused once the first peer fills it.
    #[test]
    fn the_aggregate_ceiling_refuses_a_push_past_it() {
        let receiver = PeerHoldings::with_ceilings(MAX_HOLDINGS_BYTES_PER_PEER, 16);
        let first = PeerId::random();
        assert_eq!(receiver.apply(first, full_with(vec![1])), 1);
        let second = PeerId::random();
        // 8 bytes are already retained: two more items (24 B total) do not fit the
        // 16-byte total, one (16 B) does.
        assert_eq!(receiver.apply(second, full_with(vec![2, 3])), 0);
        assert_eq!(receiver.apply(second, full_with(vec![4])), 1);
    }

    /// A refused peer recovers: ack 0 is the "resend a full set" signal, not a ban, so a
    /// later in-budget full set from the same peer is accepted and answers lookups again.
    #[test]
    fn a_refused_peer_recovers_with_an_in_budget_full_set() {
        let receiver = PeerHoldings::default();
        let peer = PeerId::random();
        let over = full_with(items(0..OVER_PEER_CEILING_ITEMS).into_iter().collect());
        assert!(over.encode().len() <= MAX_HOLDINGS_MESSAGE);
        assert_eq!(receiver.apply(peer, over), 0);
        assert!(receiver.footprint().1 <= MAX_HOLDINGS_BYTES_PER_PEER);
        assert_eq!(receiver.generation(&peer), None);
        let within = HoldingsMessage::Full {
            generation: 2,
            store_quiet: false,
            store: HoldingsSet::Exact(vec![store_fingerprint(HELD)]),
            nar: HoldingsSet::Exact(Vec::new()),
            custom: HoldingsSet::Exact(Vec::new()),
        };
        assert_eq!(receiver.apply(peer, within), 2);
        assert_eq!(receiver.may_hold_store(&peer, HELD), Some(true));
    }

    /// Request-path lookups keep answering from the last accepted set after a refusal:
    /// an over-ceiling delta never leaves a half-applied set behind.
    #[test]
    fn lookups_answer_from_the_last_accepted_set_after_a_refusal() {
        let receiver = PeerHoldings::default();
        let peer = PeerId::random();
        let full = HoldingsMessage::Full {
            generation: 1,
            store_quiet: false,
            store: HoldingsSet::Exact(vec![store_fingerprint(HELD), store_fingerprint(LATER)]),
            nar: HoldingsSet::Exact(Vec::new()),
            custom: HoldingsSet::Exact(Vec::new()),
        };
        assert_eq!(receiver.apply(peer, full), 1);
        let flood: Vec<u64> = items(0..OVER_PEER_CEILING_ITEMS).into_iter().collect();
        assert_eq!(
            receiver.apply(
                peer,
                HoldingsMessage::Delta {
                    base: 1,
                    generation: 2,
                    store_quiet: false,
                    delta: HoldingsDelta {
                        store_added: flood,
                        ..Default::default()
                    },
                }
            ),
            0
        );
        assert_eq!(receiver.may_hold_store(&peer, HELD), Some(true));
        assert_eq!(receiver.may_hold_store(&peer, LATER), Some(true));
        assert_eq!(receiver.generation(&peer), Some(1));
    }

    /// A desktop-scale peer with 150,000 servable paths fits inside the shipped message
    /// bound and per-peer retained ceiling in both Exact and Bloom encodings, supports
    /// delta updates on top, and pins the exact wire and receiver-memory byte counts.
    #[test]
    fn holdings_accept_150k_servable_paths_and_verify_wire_and_memory_costs() {
        const N: usize = 150_000;
        let synth = |salt: u64, count: usize| -> BTreeSet<u64> {
            (0..count as u64)
                .map(|i| {
                    let mut x = i.wrapping_add(salt).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                    x ^= x >> 30;
                    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
                    x ^= x >> 27;
                    x
                })
                .collect()
        };
        let store = synth(1, N);
        let nar = synth(1_000_001, N);
        let custom_all = synth(2_000_001, N);
        assert_eq!(store.len(), N);
        assert_eq!(nar.len(), N);
        assert_eq!(custom_all.len(), N);

        let peer = PeerId::random();
        for (
            encoding,
            expected_wire_public,
            expected_mem_public,
            expected_wire_all_custom,
            expected_mem_all_custom,
        ) in [
            (
                HoldingsEncoding::Exact,
                26 + 2 * N * 8,
                2 * N * 8,
                26 + 3 * N * 8,
                3 * N * 8,
            ),
            (
                HoldingsEncoding::Bloom,
                28 + 2 * (N * BLOOM_BITS_PER_ITEM).div_ceil(64) * 8,
                2 * (N * BLOOM_BITS_PER_ITEM).div_ceil(64) * 8,
                28 + 2 * (N * BLOOM_BITS_PER_ITEM).div_ceil(64) * 8 + N * 8,
                2 * (N * BLOOM_BITS_PER_ITEM).div_ceil(64) * 8 + N * 8,
            ),
        ] {
            let receiver = PeerHoldings::default();
            let mut publisher = HoldingsPublisher::new(encoding);
            let public_snap = LocalHoldings {
                store: store.clone(),
                nar: nar.clone(),
                custom: BTreeSet::new(),
                store_quiet: true,
            };
            publisher.update(public_snap.clone());
            let full = publisher.full();
            let wire = full.encode();
            assert_eq!(wire.len(), expected_wire_public, "{encoding:?} public wire");
            assert!(wire.len() <= MAX_HOLDINGS_MESSAGE);
            let decoded = HoldingsMessage::decode(&wire).expect("decode 150k public full");
            let ack = receiver.apply(peer, decoded);
            assert_eq!(
                ack,
                publisher.generation(),
                "{encoding:?} 150k public accepted"
            );
            assert_eq!(receiver.footprint(), (1, expected_mem_public));

            // Delta exchange still works at 150k paths: evict 1, add 1.
            let mut next = public_snap;
            let evicted_store = *next.store.first().unwrap();
            let evicted_nar = *next.nar.first().unwrap();
            next.store.remove(&evicted_store);
            next.nar.remove(&evicted_nar);
            let added_store = store_fingerprint(HELD);
            let added_nar = nar_fingerprint(&[0x5a; 32]);
            next.store.insert(added_store);
            next.nar.insert(added_nar);
            publisher.update(next);
            let delta = publisher.message_for(ack).expect("delta produced");
            assert!(matches!(delta, HoldingsMessage::Delta { .. }));
            let delta_wire = delta.encode();
            assert!(delta_wire.len() < 256, "delta stays tiny at 150k");
            let ack2 = receiver.apply(peer, HoldingsMessage::decode(&delta_wire).unwrap());
            assert_eq!(ack2, publisher.generation());
            assert_eq!(receiver.may_hold_store(&peer, HELD), Some(true));
            assert_eq!(receiver.may_hold_nar(&peer, &[0x5a; 32]), Some(true));

            // Worst case: all 150k paths also listed in custom still fits the per-peer ceiling.
            let mut all_custom_pub = HoldingsPublisher::new(encoding);
            all_custom_pub.update(LocalHoldings {
                store: store.clone(),
                nar: nar.clone(),
                custom: custom_all.clone(),
                store_quiet: true,
            });
            let custom_wire = all_custom_pub.full().encode();
            assert_eq!(
                custom_wire.len(),
                expected_wire_all_custom,
                "{encoding:?} all-custom wire"
            );
            let custom_ack = receiver.apply(peer, HoldingsMessage::decode(&custom_wire).unwrap());
            assert_eq!(custom_ack, all_custom_pub.generation());
            assert_eq!(receiver.footprint(), (1, expected_mem_all_custom));
        }
    }

    // ---- Stateful sequence property tests (honour PROPTEST_CASES) -----------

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

    const PROP_STORES: [&str; 6] = [
        "0123456789abcdfghijklmnpqrsvwxyz",
        "1123456789abcdfghijklmnpqrsvwxyz",
        "2123456789abcdfghijklmnpqrsvwxyz",
        "3123456789abcdfghijklmnpqrsvwxyz",
        "4123456789abcdfghijklmnpqrsvwxyz",
        "5123456789abcdfghijklmnpqrsvwxyz",
    ];

    fn prop_nar_hash(idx: usize) -> [u8; 32] {
        let mut h = [0u8; 32];
        h[0] = idx as u8;
        h[31] = (idx as u8).wrapping_mul(37).wrapping_add(11);
        h
    }

    fn bits_to_store_fps(mask: u8) -> BTreeSet<u64> {
        (0..PROP_STORES.len())
            .filter(|i| (mask & (1u8 << i)) != 0)
            .map(|i| store_fingerprint(PROP_STORES[i]))
            .collect()
    }

    fn bits_to_nar_fps(mask: u8) -> BTreeSet<u64> {
        (0..PROP_STORES.len())
            .filter(|i| (mask & (1u8 << i)) != 0)
            .map(|i| nar_fingerprint(&prop_nar_hash(i)))
            .collect()
    }

    #[derive(Debug, Clone)]
    enum DeltaBaseKind {
        Matching,
        Stale(u64),
        Future(u64),
    }

    #[derive(Debug, Clone)]
    enum HoldingsAction {
        Full {
            peer: usize,
            bloom: bool,
            generation: u64,
            store_quiet: bool,
            store_bits: u8,
            nar_bits: u8,
            custom_bits: u8,
        },
        Delta {
            peer: usize,
            base_kind: DeltaBaseKind,
            step: u64,
            store_quiet: bool,
            store_add: u8,
            store_rem: u8,
            nar_add: u8,
            nar_rem: u8,
            custom_add: u8,
            custom_rem: u8,
        },
        Retain {
            keep_mask: u8,
        },
    }

    #[derive(Debug, Clone)]
    struct ModelPeer {
        generation: u64,
        store_quiet: bool,
        encoding: HoldingsEncoding,
        store: BTreeSet<u64>,
        nar: BTreeSet<u64>,
        custom: BTreeSet<u64>,
    }

    fn holdings_action_strategy() -> impl proptest::strategy::Strategy<Value = HoldingsAction> {
        use proptest::prelude::*;
        let full = (
            0usize..5,
            any::<bool>(),
            1u64..=12,
            any::<bool>(),
            0u8..64,
            0u8..64,
            0u8..64,
        )
            .prop_map(
                |(peer, bloom, generation, store_quiet, store_bits, nar_bits, custom_bits)| {
                    HoldingsAction::Full {
                        peer,
                        bloom,
                        generation,
                        store_quiet,
                        store_bits,
                        nar_bits,
                        custom_bits,
                    }
                },
            );
        let base_kind = prop_oneof![
            3 => Just(DeltaBaseKind::Matching),
            2 => (1u64..=5).prop_map(DeltaBaseKind::Stale),
            2 => (1u64..=5).prop_map(DeltaBaseKind::Future),
        ];
        let delta = (
            0usize..5,
            base_kind,
            0u64..=4,
            any::<bool>(),
            (0u8..64, 0u8..64, 0u8..64, 0u8..64, 0u8..64, 0u8..64),
        )
            .prop_map(
                |(
                    peer,
                    base_kind,
                    step,
                    store_quiet,
                    (store_add, store_rem, nar_add, nar_rem, custom_add, custom_rem),
                )| {
                    HoldingsAction::Delta {
                        peer,
                        base_kind,
                        step,
                        store_quiet,
                        store_add,
                        store_rem,
                        nar_add,
                        nar_rem,
                        custom_add,
                        custom_rem,
                    }
                },
            );
        let retain = (0u8..32).prop_map(|keep_mask| HoldingsAction::Retain { keep_mask });
        prop_oneof![
            4 => full,
            4 => delta,
            2 => retain,
        ]
    }

    #[test]
    fn prop_peer_holdings_stateful_sequences_preserve_invariants() {
        use proptest::prelude::*;
        let strategy = prop::collection::vec(holdings_action_strategy(), 1..=35);
        prop_runner()
            .run(&strategy, |actions| {
                let peers: Vec<PeerId> = (0..5).map(|_| PeerId::random()).collect();
                let unknown_peer = PeerId::random();
                let receiver = PeerHoldings::default();
                let mut model: HashMap<PeerId, ModelPeer> = HashMap::new();

                for action in actions {
                    match action {
                        HoldingsAction::Full {
                            peer,
                            bloom,
                            generation,
                            store_quiet,
                            store_bits,
                            nar_bits,
                            custom_bits,
                        } => {
                            let peer_id = peers[peer];
                            let encoding = if bloom {
                                HoldingsEncoding::Bloom
                            } else {
                                HoldingsEncoding::Exact
                            };
                            let store = bits_to_store_fps(store_bits);
                            let nar = bits_to_nar_fps(nar_bits);
                            let custom = bits_to_store_fps(custom_bits);
                            let msg = HoldingsMessage::Full {
                                generation,
                                store_quiet,
                                store: HoldingsSet::build(encoding, &store),
                                nar: HoldingsSet::build(encoding, &nar),
                                custom: HoldingsSet::build(encoding, &custom),
                            };
                            let decoded = HoldingsMessage::decode(&msg.encode())
                                .map_err(|e| TestCaseError::fail(format!("decode full: {e}")))?;
                            prop_assert_eq!(&decoded, &msg);
                            let ack = receiver.apply_inner(peer_id, decoded, true);
                            prop_assert_eq!(ack, generation);
                            model.insert(
                                peer_id,
                                ModelPeer {
                                    generation,
                                    store_quiet,
                                    encoding,
                                    store,
                                    nar,
                                    custom,
                                },
                            );
                        }
                        HoldingsAction::Delta {
                            peer,
                            base_kind,
                            step,
                            store_quiet,
                            store_add,
                            store_rem,
                            nar_add,
                            nar_rem,
                            custom_add,
                            custom_rem,
                        } => {
                            let peer_id = peers[peer];
                            let cur_gen = model.get(&peer_id).map(|m| m.generation);
                            let base = match (cur_gen, base_kind) {
                                (Some(g), DeltaBaseKind::Matching) => g,
                                (Some(g), DeltaBaseKind::Stale(d)) => g.saturating_sub(d),
                                (Some(g), DeltaBaseKind::Future(d)) => g + d,
                                (None, DeltaBaseKind::Matching) => 1,
                                (None, DeltaBaseKind::Stale(d)) => d,
                                (None, DeltaBaseKind::Future(d)) => d + 1,
                            };
                            let effective_step = if base == 0 { step.max(1) } else { step };
                            let generation = base + effective_step;
                            let delta = if effective_step == 0 {
                                HoldingsDelta::default()
                            } else {
                                HoldingsDelta {
                                    store_added: bits_to_store_fps(store_add).into_iter().collect(),
                                    store_removed: bits_to_store_fps(store_rem)
                                        .into_iter()
                                        .collect(),
                                    nar_added: bits_to_nar_fps(nar_add).into_iter().collect(),
                                    nar_removed: bits_to_nar_fps(nar_rem).into_iter().collect(),
                                    custom_added: bits_to_store_fps(custom_add)
                                        .into_iter()
                                        .collect(),
                                    custom_removed: bits_to_store_fps(custom_rem)
                                        .into_iter()
                                        .collect(),
                                }
                            };
                            let msg = HoldingsMessage::Delta {
                                base,
                                generation,
                                store_quiet,
                                delta: delta.clone(),
                            };
                            let decoded = HoldingsMessage::decode(&msg.encode())
                                .map_err(|e| TestCaseError::fail(format!("decode delta: {e}")))?;
                            prop_assert_eq!(&decoded, &msg);
                            let ack = receiver.apply_inner(peer_id, decoded, true);

                            match model.get_mut(&peer_id) {
                                None => {
                                    prop_assert_eq!(ack, 0);
                                }
                                Some(m) if m.generation != base => {
                                    // Out-of-order / stale delta is ignored; ack stays at current generation.
                                    prop_assert_eq!(ack, m.generation);
                                }
                                Some(m) if effective_step == 0 => {
                                    // In-sync keepalive updates store_quiet only.
                                    prop_assert_eq!(ack, m.generation);
                                    m.store_quiet = store_quiet;
                                }
                                Some(m) => {
                                    prop_assert_eq!(ack, generation);
                                    m.generation = generation;
                                    m.store_quiet = store_quiet;
                                    match m.encoding {
                                        HoldingsEncoding::Exact => {
                                            m.store.extend(&delta.store_added);
                                            for r in &delta.store_removed {
                                                m.store.remove(r);
                                            }
                                            m.nar.extend(&delta.nar_added);
                                            for r in &delta.nar_removed {
                                                m.nar.remove(r);
                                            }
                                            m.custom.extend(&delta.custom_added);
                                            for r in &delta.custom_removed {
                                                m.custom.remove(r);
                                            }
                                        }
                                        HoldingsEncoding::Bloom => {
                                            // Bloom inserts additions and never forgets until next Full.
                                            m.store.extend(&delta.store_added);
                                            m.nar.extend(&delta.nar_added);
                                            m.custom.extend(&delta.custom_added);
                                        }
                                    }
                                }
                            }
                        }
                        HoldingsAction::Retain { keep_mask } => {
                            let kept: BTreeSet<PeerId> = (0..peers.len())
                                .filter(|i| (keep_mask & (1u8 << i)) != 0)
                                .map(|i| peers[i])
                                .collect();
                            receiver.retain(|p| kept.contains(p));
                            model.retain(|p, _| kept.contains(p));
                        }
                    }

                    // Check invariants after every single step.
                    prop_assert_eq!(receiver.footprint().0, model.len());
                    prop_assert!(receiver.footprint().1 <= MAX_HOLDINGS_BYTES_TOTAL);

                    // Permanently unknown peer always yields None.
                    prop_assert_eq!(receiver.generation(&unknown_peer), None);
                    prop_assert_eq!(receiver.store_quiet(&unknown_peer), None);
                    prop_assert_eq!(receiver.may_hold_store(&unknown_peer, PROP_STORES[0]), None);
                    prop_assert_eq!(
                        receiver.may_hold_nar(&unknown_peer, &prop_nar_hash(0)),
                        None
                    );

                    for peer_id in &peers {
                        match model.get(peer_id) {
                            None => {
                                prop_assert_eq!(receiver.generation(peer_id), None);
                                prop_assert_eq!(receiver.store_quiet(peer_id), None);
                                for (idx, store_hash) in PROP_STORES.iter().enumerate() {
                                    prop_assert_eq!(
                                        receiver.may_hold_store(peer_id, store_hash),
                                        None
                                    );
                                    prop_assert_eq!(
                                        receiver.may_be_custom(peer_id, store_hash),
                                        None
                                    );
                                    prop_assert_eq!(
                                        receiver.may_hold_nar(peer_id, &prop_nar_hash(idx)),
                                        None
                                    );
                                }
                            }
                            Some(m) => {
                                prop_assert_eq!(receiver.generation(peer_id), Some(m.generation));
                                prop_assert_eq!(receiver.store_quiet(peer_id), Some(m.store_quiet));
                                for (idx, store_hash) in PROP_STORES.iter().enumerate() {
                                    let sfp = store_fingerprint(store_hash);
                                    let nfp = nar_fingerprint(&prop_nar_hash(idx));
                                    let held_store = m.store.contains(&sfp);
                                    let held_custom = m.custom.contains(&sfp);
                                    let held_nar = m.nar.contains(&nfp);
                                    match m.encoding {
                                        HoldingsEncoding::Exact => {
                                            prop_assert_eq!(
                                                receiver.may_hold_store(peer_id, store_hash),
                                                Some(held_store)
                                            );
                                            prop_assert_eq!(
                                                receiver.may_be_custom(peer_id, store_hash),
                                                Some(held_custom)
                                            );
                                            prop_assert_eq!(
                                                receiver.may_hold_nar(peer_id, &prop_nar_hash(idx)),
                                                Some(held_nar)
                                            );
                                        }
                                        HoldingsEncoding::Bloom => {
                                            if held_store {
                                                prop_assert_eq!(
                                                    receiver.may_hold_store(peer_id, store_hash),
                                                    Some(true)
                                                );
                                            }
                                            if held_custom {
                                                prop_assert_eq!(
                                                    receiver.may_be_custom(peer_id, store_hash),
                                                    Some(true)
                                                );
                                            }
                                            if held_nar {
                                                prop_assert_eq!(
                                                    receiver
                                                        .may_hold_nar(peer_id, &prop_nar_hash(idx)),
                                                    Some(true)
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    for store_hash in PROP_STORES {
                        let sfp = store_fingerprint(store_hash);
                        let expected = model.iter().any(|(peer, m)| {
                            if m.encoding == HoldingsEncoding::Exact {
                                m.store.contains(&sfp) && m.custom.contains(&sfp)
                            } else {
                                receiver.may_hold_store(peer, store_hash) == Some(true)
                                    && receiver.may_be_custom(peer, store_hash) == Some(true)
                            }
                        });
                        prop_assert_eq!(receiver.known_custom_store(store_hash), expected);
                    }
                }
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn prop_peer_holdings_publisher_churn_and_replayed_deltas() {
        use proptest::prelude::*;
        let step_strategy = (
            0u8..64,
            0u8..64,
            0u8..64,
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
        );
        let strategy = (any::<bool>(), prop::collection::vec(step_strategy, 1..=30));
        prop_runner()
            .run(&strategy, |(use_bloom, steps)| {
                let encoding = if use_bloom {
                    HoldingsEncoding::Bloom
                } else {
                    HoldingsEncoding::Exact
                };
                let peer = PeerId::random();
                let receiver = PeerHoldings::default();
                let mut publisher = HoldingsPublisher::new(encoding);
                let mut acked = 0u64;
                let mut seen_deltas: Vec<HoldingsMessage> = Vec::new();

                for (store_bits, nar_bits, custom_bits, store_quiet, lose_ack, replay_stale) in
                    steps
                {
                    let snap = LocalHoldings {
                        store: bits_to_store_fps(store_bits),
                        nar: bits_to_nar_fps(nar_bits),
                        custom: bits_to_store_fps(custom_bits),
                        store_quiet,
                    };
                    publisher.update(snap.clone());
                    if let Some(msg) = publisher.message_for(acked) {
                        let decoded = HoldingsMessage::decode(&msg.encode())
                            .map_err(|e| TestCaseError::fail(format!("decode: {e}")))?;
                        if matches!(decoded, HoldingsMessage::Delta { .. }) {
                            seen_deltas.push(decoded.clone());
                        }
                        let ack = receiver.apply(peer, decoded);
                        if !lose_ack {
                            acked = ack;
                        }
                        if ack == publisher.generation() {
                            prop_assert_eq!(receiver.store_quiet(&peer), Some(store_quiet));
                            for (idx, store_hash) in PROP_STORES.iter().enumerate() {
                                let sfp = store_fingerprint(store_hash);
                                let nfp = nar_fingerprint(&prop_nar_hash(idx));
                                if snap.store.contains(&sfp) {
                                    prop_assert_eq!(
                                        receiver.may_hold_store(&peer, store_hash),
                                        Some(true)
                                    );
                                }
                                if snap.nar.contains(&nfp) {
                                    prop_assert_eq!(
                                        receiver.may_hold_nar(&peer, &prop_nar_hash(idx)),
                                        Some(true)
                                    );
                                }
                                if encoding == HoldingsEncoding::Exact {
                                    prop_assert_eq!(
                                        receiver.may_hold_store(&peer, store_hash),
                                        Some(snap.store.contains(&sfp))
                                    );
                                    prop_assert_eq!(
                                        receiver.may_be_custom(&peer, store_hash),
                                        Some(snap.custom.contains(&sfp))
                                    );
                                }
                            }
                        }
                    }

                    // Replaying an older delta must never regress generation or flip store_quiet.
                    if replay_stale
                        && let Some(old_delta) = seen_deltas.first()
                        && let Some(cur_gen) = receiver.generation(&peer)
                        && let HoldingsMessage::Delta { base, .. } = old_delta
                        && *base < cur_gen
                    {
                        let cur_quiet = receiver.store_quiet(&peer);
                        let stale_ack = receiver.apply(peer, old_delta.clone());
                        prop_assert_eq!(stale_ack, cur_gen);
                        prop_assert_eq!(receiver.generation(&peer), Some(cur_gen));
                        prop_assert_eq!(receiver.store_quiet(&peer), cur_quiet);
                    }
                }
                Ok(())
            })
            .unwrap();
    }

    const ADV_UNIVERSE: usize = 32;

    fn adv_store_hash(idx: usize) -> String {
        // Valid 32-character nixbase32 prefix keyed by idx.
        const ALPHABET: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";
        let ch = ALPHABET[idx % ALPHABET.len()] as char;
        format!("{ch}{ch}23456789abcdfghijklmnpqrsvwxyz")
    }

    fn adv_nar_hash(idx: usize) -> [u8; 32] {
        let mut h = [0u8; 32];
        h[0] = (idx as u8).wrapping_add(0x40);
        h[15] = (idx as u8).wrapping_mul(19).wrapping_add(7);
        h[31] = (idx as u8).wrapping_mul(53).wrapping_add(3);
        h
    }

    #[derive(Debug, Clone)]
    enum ExactAdversarialAction {
        Full {
            generation: u64,
            store_quiet: bool,
            store_idxs: Vec<usize>,
            nar_idxs: Vec<usize>,
            custom_idxs: Vec<usize>,
        },
        OversizedFull {
            generation: u64,
            store_quiet: bool,
            extra_items: usize,
        },
        Delta {
            base_kind: DeltaBaseKind,
            step: u64,
            store_quiet: bool,
            store_added: Vec<usize>,
            store_removed: Vec<usize>,
            nar_added: Vec<usize>,
            nar_removed: Vec<usize>,
            custom_added: Vec<usize>,
            custom_removed: Vec<usize>,
        },
        OversizedDelta {
            step: u64,
            extra_items: usize,
        },
        CorruptWire {
            raw: Vec<u8>,
        },
    }

    fn exact_adversarial_action_strategy()
    -> impl proptest::strategy::Strategy<Value = ExactAdversarialAction> {
        use proptest::prelude::*;
        let idx_list = prop::collection::vec(0usize..ADV_UNIVERSE, 0..=14);
        let full = (
            1u64..=20,
            any::<bool>(),
            idx_list.clone(),
            idx_list.clone(),
            idx_list.clone(),
        )
            .prop_map(
                |(generation, store_quiet, store_idxs, nar_idxs, custom_idxs)| {
                    ExactAdversarialAction::Full {
                        generation,
                        store_quiet,
                        store_idxs,
                        nar_idxs,
                        custom_idxs,
                    }
                },
            );
        let oversized_full = (1u64..=20, any::<bool>(), 1usize..=16).prop_map(
            |(generation, store_quiet, extra_items)| ExactAdversarialAction::OversizedFull {
                generation,
                store_quiet,
                extra_items,
            },
        );
        let base_kind = prop_oneof![
            4 => Just(DeltaBaseKind::Matching),
            2 => (1u64..=6).prop_map(DeltaBaseKind::Stale),
            2 => (1u64..=6).prop_map(DeltaBaseKind::Future),
        ];
        let delta = (
            base_kind,
            0u64..=5,
            any::<bool>(),
            (
                idx_list.clone(),
                idx_list.clone(),
                idx_list.clone(),
                idx_list.clone(),
                idx_list.clone(),
                idx_list,
            ),
        )
            .prop_map(
                |(
                    base_kind,
                    step,
                    store_quiet,
                    (
                        store_added,
                        store_removed,
                        nar_added,
                        nar_removed,
                        custom_added,
                        custom_removed,
                    ),
                )| {
                    ExactAdversarialAction::Delta {
                        base_kind,
                        step,
                        store_quiet,
                        store_added,
                        store_removed,
                        nar_added,
                        nar_removed,
                        custom_added,
                        custom_removed,
                    }
                },
            );
        let oversized_delta = (1u64..=4, 1usize..=16).prop_map(|(step, extra_items)| {
            ExactAdversarialAction::OversizedDelta { step, extra_items }
        });
        let corrupt_wire = prop::collection::vec(any::<u8>(), 0..=48)
            .prop_map(|raw| ExactAdversarialAction::CorruptWire { raw });

        prop_oneof![
            3 => full,
            2 => oversized_full,
            5 => delta,
            2 => oversized_delta,
            2 => corrupt_wire,
        ]
    }

    #[test]
    fn prop_exact_holdings_adversarial_sequences_match_model_and_cap() {
        use proptest::prelude::*;
        let store_hashes: Vec<String> = (0..ADV_UNIVERSE).map(adv_store_hash).collect();
        let store_fps: Vec<u64> = store_hashes.iter().map(|s| store_fingerprint(s)).collect();
        let nar_hashes: Vec<[u8; 32]> = (0..ADV_UNIVERSE).map(adv_nar_hash).collect();
        let nar_fps: Vec<u64> = nar_hashes.iter().map(nar_fingerprint).collect();

        // Cap in 8..=32 items (64..=256 bytes, always <= MAX_HOLDINGS_BYTES_PER_PEER) so
        // oversized Full and Delta frames repeatedly exercise transactional ceiling refusal.
        let strategy = (
            8usize..=32,
            prop::collection::vec(exact_adversarial_action_strategy(), 1..=45),
        );

        prop_runner()
            .run(&strategy, |(cap_items, actions)| {
                let cap_bytes = cap_items * 8;
                prop_assert!(cap_bytes <= MAX_HOLDINGS_BYTES_PER_PEER);

                type ExactModel = (u64, bool, BTreeSet<u64>, BTreeSet<u64>, BTreeSet<u64>);
                let peer = PeerId::random();
                let receiver = PeerHoldings::with_ceilings(cap_bytes, cap_bytes);
                let mut model: Option<ExactModel> = None;

                for action in actions {
                    match action {
                        ExactAdversarialAction::Full {
                            generation,
                            store_quiet,
                            store_idxs,
                            nar_idxs,
                            custom_idxs,
                        } => {
                            let store: BTreeSet<u64> =
                                store_idxs.iter().map(|&i| store_fps[i]).collect();
                            let nar: BTreeSet<u64> = nar_idxs.iter().map(|&i| nar_fps[i]).collect();
                            let custom: BTreeSet<u64> =
                                custom_idxs.iter().map(|&i| store_fps[i]).collect();
                            let msg = HoldingsMessage::Full {
                                generation,
                                store_quiet,
                                store: HoldingsSet::build(HoldingsEncoding::Exact, &store),
                                nar: HoldingsSet::build(HoldingsEncoding::Exact, &nar),
                                custom: HoldingsSet::build(HoldingsEncoding::Exact, &custom),
                            };
                            let decoded = HoldingsMessage::decode(&msg.encode())
                                .map_err(|e| TestCaseError::fail(format!("decode full: {e}")))?;
                            prop_assert_eq!(&decoded, &msg);

                            let ack = receiver.apply(peer, decoded);
                            let total_bytes = (store.len() + nar.len() + custom.len()) * 8;
                            if total_bytes <= cap_bytes {
                                prop_assert_eq!(ack, generation);
                                model = Some((generation, store_quiet, store, nar, custom));
                            } else {
                                // Over-cap Full must be refused whole, leaving prior state intact.
                                prop_assert_eq!(ack, 0);
                            }
                        }
                        ExactAdversarialAction::OversizedFull {
                            generation,
                            store_quiet,
                            extra_items,
                        } => {
                            let over_items = cap_items + extra_items;
                            let over_store: BTreeSet<u64> = (1u64..=(over_items as u64)).collect();
                            let msg = HoldingsMessage::Full {
                                generation,
                                store_quiet,
                                store: HoldingsSet::build(HoldingsEncoding::Exact, &over_store),
                                nar: HoldingsSet::Exact(Vec::new()),
                                custom: HoldingsSet::Exact(Vec::new()),
                            };
                            let decoded = HoldingsMessage::decode(&msg.encode()).map_err(|e| {
                                TestCaseError::fail(format!("decode oversized full: {e}"))
                            })?;
                            let ack = receiver.apply(peer, decoded);
                            prop_assert_eq!(ack, 0);
                        }
                        ExactAdversarialAction::Delta {
                            base_kind,
                            step,
                            store_quiet,
                            store_added,
                            store_removed,
                            nar_added,
                            nar_removed,
                            custom_added,
                            custom_removed,
                        } => {
                            let cur_gen = model.as_ref().map(|m| m.0);
                            let base = match (cur_gen, base_kind) {
                                (Some(g), DeltaBaseKind::Matching) => g,
                                (Some(g), DeltaBaseKind::Stale(d)) => g.saturating_sub(d),
                                (Some(g), DeltaBaseKind::Future(d)) => g + d,
                                (None, DeltaBaseKind::Matching) => 1,
                                (None, DeltaBaseKind::Stale(d)) => d,
                                (None, DeltaBaseKind::Future(d)) => d + 1,
                            };
                            let effective_step = if base == 0 { step.max(1) } else { step };
                            let generation = base + effective_step;
                            // Intentionally keep duplicates & add/remove overlap in Delta lists.
                            let delta = if effective_step == 0 {
                                HoldingsDelta::default()
                            } else {
                                HoldingsDelta {
                                    store_added: store_added
                                        .iter()
                                        .map(|&i| store_fps[i])
                                        .collect(),
                                    store_removed: store_removed
                                        .iter()
                                        .map(|&i| store_fps[i])
                                        .collect(),
                                    nar_added: nar_added.iter().map(|&i| nar_fps[i]).collect(),
                                    nar_removed: nar_removed.iter().map(|&i| nar_fps[i]).collect(),
                                    custom_added: custom_added
                                        .iter()
                                        .map(|&i| store_fps[i])
                                        .collect(),
                                    custom_removed: custom_removed
                                        .iter()
                                        .map(|&i| store_fps[i])
                                        .collect(),
                                }
                            };
                            let msg = HoldingsMessage::Delta {
                                base,
                                generation,
                                store_quiet,
                                delta: delta.clone(),
                            };
                            let decoded = HoldingsMessage::decode(&msg.encode())
                                .map_err(|e| TestCaseError::fail(format!("decode delta: {e}")))?;
                            prop_assert_eq!(&decoded, &msg);

                            let ack = receiver.apply(peer, decoded);
                            match &mut model {
                                None => prop_assert_eq!(ack, 0),
                                Some(m) if m.0 != base => prop_assert_eq!(ack, m.0),
                                Some(m) if effective_step == 0 => {
                                    prop_assert_eq!(ack, m.0);
                                    m.1 = store_quiet;
                                }
                                Some(m) => {
                                    let mut next_store = m.2.clone();
                                    let mut next_nar = m.3.clone();
                                    let mut next_custom = m.4.clone();
                                    next_store.extend(&delta.store_added);
                                    for r in &delta.store_removed {
                                        next_store.remove(r);
                                    }
                                    next_nar.extend(&delta.nar_added);
                                    for r in &delta.nar_removed {
                                        next_nar.remove(r);
                                    }
                                    next_custom.extend(&delta.custom_added);
                                    for r in &delta.custom_removed {
                                        next_custom.remove(r);
                                    }
                                    let next_bytes =
                                        (next_store.len() + next_nar.len() + next_custom.len()) * 8;
                                    if next_bytes <= cap_bytes {
                                        prop_assert_eq!(ack, generation);
                                        *m = (
                                            generation,
                                            store_quiet,
                                            next_store,
                                            next_nar,
                                            next_custom,
                                        );
                                    } else {
                                        // Transactional rollback: over-cap delta changes nothing.
                                        prop_assert_eq!(ack, 0);
                                    }
                                }
                            }
                        }
                        ExactAdversarialAction::OversizedDelta { step, extra_items } => {
                            if let Some(m) = &model {
                                let base = m.0;
                                let generation = base + step;
                                let add_count = cap_items + extra_items;
                                let added: Vec<u64> =
                                    (1_000_000u64..(1_000_000u64 + add_count as u64)).collect();
                                let msg = HoldingsMessage::Delta {
                                    base,
                                    generation,
                                    store_quiet: !m.1,
                                    delta: HoldingsDelta {
                                        store_added: added,
                                        ..HoldingsDelta::default()
                                    },
                                };
                                let ack = receiver.apply(peer, msg);
                                prop_assert_eq!(ack, 0);
                            }
                        }
                        ExactAdversarialAction::CorruptWire { raw } => {
                            // Arbitrary hostile wire bytes must never panic on decode.
                            let _ = HoldingsMessage::decode(&raw);
                        }
                    }

                    // Post-step invariants: strict ceiling + exact BTreeSet equivalence.
                    let (_, used_bytes) = receiver.footprint();
                    prop_assert!(
                        used_bytes <= cap_bytes && used_bytes <= MAX_HOLDINGS_BYTES_PER_PEER,
                        "footprint {used_bytes} exceeded cap {cap_bytes}"
                    );

                    match &model {
                        None => {
                            prop_assert_eq!(receiver.generation(&peer), None);
                            prop_assert_eq!(receiver.store_quiet(&peer), None);
                            prop_assert_eq!(used_bytes, 0);
                        }
                        Some((generation, quiet, store, nar, custom)) => {
                            prop_assert_eq!(receiver.generation(&peer), Some(*generation));
                            prop_assert_eq!(receiver.store_quiet(&peer), Some(*quiet));
                            prop_assert_eq!(
                                used_bytes,
                                (store.len() + nar.len() + custom.len()) * 8
                            );
                            for i in 0..ADV_UNIVERSE {
                                prop_assert_eq!(
                                    receiver.may_hold_store(&peer, &store_hashes[i]),
                                    Some(store.contains(&store_fps[i]))
                                );
                                prop_assert_eq!(
                                    receiver.may_be_custom(&peer, &store_hashes[i]),
                                    Some(custom.contains(&store_fps[i]))
                                );
                                prop_assert_eq!(
                                    receiver.may_hold_nar(&peer, &nar_hashes[i]),
                                    Some(nar.contains(&nar_fps[i]))
                                );
                            }
                        }
                    }
                }
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn prop_exact_holdings_default_never_exceeds_max_per_peer_bytes() {
        use proptest::prelude::*;
        const MAX_ITEMS_PER_PEER: usize = MAX_HOLDINGS_BYTES_PER_PEER / 8;

        let strategy = (
            prop::collection::vec(0usize..ADV_UNIVERSE, 0..=8),
            0usize..=MAX_ITEMS_PER_PEER,
            0usize..=MAX_ITEMS_PER_PEER,
            1usize..=512,
        );
        prop_runner()
            .run(&strategy, |(seed_idxs, w1, w2, extra)| {
                let peer = PeerId::random();
                let receiver = PeerHoldings::default();

                let seed_store: BTreeSet<u64> = seed_idxs
                    .iter()
                    .map(|&i| store_fingerprint(&adv_store_hash(i)))
                    .collect();
                let seed_ack = receiver.apply(
                    peer,
                    HoldingsMessage::Full {
                        generation: 1,
                        store_quiet: true,
                        store: HoldingsSet::build(HoldingsEncoding::Exact, &seed_store),
                        nar: HoldingsSet::Exact(Vec::new()),
                        custom: HoldingsSet::Exact(Vec::new()),
                    },
                );
                prop_assert_eq!(seed_ack, 1);

                // Split MAX_ITEMS_PER_PEER + extra across the three Exact sets.
                let total_over = MAX_ITEMS_PER_PEER + extra;
                let a = w1.min(total_over);
                let b = w2.min(total_over - a);
                let c = total_over - a - b;
                let refused = receiver.apply(
                    peer,
                    HoldingsMessage::Full {
                        generation: 2,
                        store_quiet: false,
                        store: HoldingsSet::Exact(vec![0u64; a]),
                        nar: HoldingsSet::Exact(vec![0u64; b]),
                        custom: HoldingsSet::Exact(vec![0u64; c]),
                    },
                );
                prop_assert_eq!(refused, 0);
                prop_assert!(receiver.footprint().1 <= MAX_HOLDINGS_BYTES_PER_PEER);
                prop_assert_eq!(receiver.footprint().1, seed_store.len() * 8);
                prop_assert_eq!(receiver.generation(&peer), Some(1));
                prop_assert_eq!(receiver.store_quiet(&peer), Some(true));
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn prop_bloom_zero_false_negatives_over_wire_roundtrip() {
        use proptest::array::uniform32;
        use proptest::prelude::*;

        // Nixbase32 32-char store hashes and raw 32-byte NAR sha256 digests, 0..256 items each,
        // plus an optional Bloom delta of added fingerprints.
        let store_hash_strat = prop::collection::vec(0usize..32, 32).prop_map(|idxs| {
            const ALPHABET: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";
            idxs.into_iter()
                .map(|i| ALPHABET[i] as char)
                .collect::<String>()
        });
        let strategy = (
            prop::collection::vec(store_hash_strat.clone(), 0..256),
            prop::collection::vec(uniform32(any::<u8>()), 0..256),
            prop::collection::vec(store_hash_strat.clone(), 0..64),
            prop::collection::vec(store_hash_strat, 0..32),
            prop::collection::vec(uniform32(any::<u8>()), 0..32),
            any::<bool>(),
        );

        prop_runner()
            .run(
                &strategy,
                |(
                    store_hashes,
                    nar_hashes,
                    custom_hashes,
                    delta_stores,
                    delta_nars,
                    store_quiet,
                )| {
                    let store_fps: BTreeSet<u64> =
                        store_hashes.iter().map(|h| store_fingerprint(h)).collect();
                    let nar_fps: BTreeSet<u64> = nar_hashes.iter().map(nar_fingerprint).collect();
                    let custom_fps: BTreeSet<u64> =
                        custom_hashes.iter().map(|h| store_fingerprint(h)).collect();

                    let full_msg = HoldingsMessage::Full {
                        generation: 1,
                        store_quiet,
                        store: HoldingsSet::build(HoldingsEncoding::Bloom, &store_fps),
                        nar: HoldingsSet::build(HoldingsEncoding::Bloom, &nar_fps),
                        custom: HoldingsSet::build(HoldingsEncoding::Bloom, &custom_fps),
                    };

                    // Wire encode -> decode round-trip.
                    let wire = full_msg.encode();
                    prop_assert!(wire.len() <= MAX_HOLDINGS_MESSAGE);
                    let decoded = HoldingsMessage::decode(&wire)
                        .map_err(|e| TestCaseError::fail(format!("bloom full decode: {e}")))?;
                    prop_assert_eq!(&decoded, &full_msg);

                    let peer = PeerId::random();
                    let receiver = PeerHoldings::default();
                    let ack = receiver.apply(peer, decoded);
                    prop_assert_eq!(ack, 1);

                    // Receiver footprint never exceeds MAX_HOLDINGS_BYTES_PER_PEER.
                    let (peer_count, retained_bytes) = receiver.footprint();
                    prop_assert_eq!(peer_count, 1);
                    prop_assert!(retained_bytes <= MAX_HOLDINGS_BYTES_PER_PEER);

                    // Zero false negatives for every inserted store, nar, and custom fingerprint.
                    for h in &store_hashes {
                        prop_assert_eq!(receiver.may_hold_store(&peer, h), Some(true));
                    }
                    for h in &nar_hashes {
                        prop_assert_eq!(receiver.may_hold_nar(&peer, h), Some(true));
                    }
                    for h in &custom_hashes {
                        prop_assert_eq!(receiver.may_be_custom(&peer, h), Some(true));
                    }

                    // Apply a wire-round-tripped delta adding more store/nar fingerprints: all
                    // previously inserted AND newly added fingerprints must still test true.
                    let delta_msg = HoldingsMessage::Delta {
                        base: 1,
                        generation: 2,
                        store_quiet: !store_quiet,
                        delta: HoldingsDelta {
                            store_added: delta_stores
                                .iter()
                                .map(|h| store_fingerprint(h))
                                .collect(),
                            nar_added: delta_nars.iter().map(nar_fingerprint).collect(),
                            ..HoldingsDelta::default()
                        },
                    };
                    let delta_wire = delta_msg.encode();
                    prop_assert!(delta_wire.len() <= MAX_HOLDINGS_MESSAGE);
                    let decoded_delta = HoldingsMessage::decode(&delta_wire)
                        .map_err(|e| TestCaseError::fail(format!("bloom delta decode: {e}")))?;
                    prop_assert_eq!(&decoded_delta, &delta_msg);
                    prop_assert_eq!(receiver.apply(peer, decoded_delta), 2);
                    prop_assert!(receiver.footprint().1 <= MAX_HOLDINGS_BYTES_PER_PEER);

                    for h in store_hashes.iter().chain(delta_stores.iter()) {
                        prop_assert_eq!(receiver.may_hold_store(&peer, h), Some(true));
                    }
                    for h in nar_hashes.iter().chain(delta_nars.iter()) {
                        prop_assert_eq!(receiver.may_hold_nar(&peer, h), Some(true));
                    }
                    Ok(())
                },
            )
            .unwrap();
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    // Model the retained vector after a duplicate merge without bringing
    // sorting and allocator internals into the budget proof. The concrete
    // duplicate/cancellation tests exercise the full merge separately.
    #[kani::proof]
    #[kani::unwind(6)]
    fn proof_security_sec23_duplicate_delta_respects_capacity() {
        let item: u64 = kani::any();
        let mut items = vec![item, item];
        let _ = items.pop();
        let set = HoldingsSet::Exact(items);
        let limit: usize = kani::any();
        let bytes = 2 * size_of::<u64>();
        let admitted = holdings_budget_admits(set.retained_slots(), 0, 0, 0, limit, limit);
        assert_eq!(admitted, (bytes <= limit).then_some(bytes));
    }

    // A replay of an identical store filter carries no new membership information.
    // Scope: one legal word, arbitrary bits and every supported probe count.
    #[kani::proof]
    #[kani::unwind(10)]
    fn proof_security_sec03_identical_bloom_has_no_gain() {
        let hashes: u8 = kani::any();
        kani::assume((1..=32).contains(&hashes));
        let word: u64 = kani::any();
        let old = HoldingsSet::Bloom {
            hashes,
            words: vec![word],
        };
        let new = HoldingsSet::Bloom {
            hashes,
            words: vec![word],
        };
        let gain = gained_by_full(Some(&old), &new);
        assert!(
            matches!(gain, GainedStore::Items(items) if items.is_empty()),
            "an identical Bloom filter must not invalidate cached absences"
        );
    }

    #[kani::proof]
    fn proof_bloom_sizing_and_bit_location_safe() {
        let item_count: usize = kani::any();
        if let Some(words) = bloom_word_count(item_count) {
            assert!(words >= 1);
            let bytes = words.checked_mul(8);
            assert!(bytes.is_some());
            let total_bits = u64::try_from(words).ok().and_then(|w| w.checked_mul(64));
            assert!(total_bits.is_some());
            let required_bits = item_count.checked_mul(BLOOM_BITS_PER_ITEM);
            assert!(required_bits.is_some());
            assert!(total_bits.unwrap() >= required_bits.unwrap() as u64);
        }

        let item: u64 = kani::any();
        let probe_index: u8 = kani::any();
        let word_count: usize = kani::any();
        let loc = bloom_bit_location(item, probe_index, word_count);
        if word_count == 0 {
            assert!(loc.is_none());
        } else if let Some((word_idx, mask)) = loc {
            assert!(word_idx < word_count);
            assert!(mask != 0 && mask.is_power_of_two());
        } else {
            assert!(
                u64::try_from(word_count)
                    .ok()
                    .and_then(|w| w.checked_mul(64))
                    .is_none()
            );
        }
    }

    #[kani::proof]
    fn proof_holdings_byte_budget_never_overflows_or_admits_oversized() {
        let message_len: usize = kani::any();
        assert_eq!(
            holdings_message_within_limit(message_len),
            message_len <= MAX_HOLDINGS_MESSAGE
        );

        let store_len: usize = kani::any();
        let nar_len: usize = kani::any();
        let custom_len: usize = kani::any();
        let other_peers_bytes: usize = kani::any();

        let admitted = holdings_budget_admits(
            store_len,
            nar_len,
            custom_len,
            other_peers_bytes,
            MAX_HOLDINGS_BYTES_PER_PEER,
            MAX_HOLDINGS_BYTES_TOTAL,
        );
        if let Some(peer_bytes) = admitted {
            assert!(peer_bytes <= MAX_HOLDINGS_BYTES_PER_PEER);
            assert!(other_peers_bytes <= MAX_HOLDINGS_BYTES_TOTAL);
            assert!(peer_bytes <= MAX_HOLDINGS_BYTES_TOTAL - other_peers_bytes);
            assert_eq!(store_len * 8 + nar_len * 8 + custom_len * 8, peer_bytes);
        } else {
            let exact = store_len
                .checked_mul(8)
                .and_then(|s| nar_len.checked_mul(8).and_then(|n| s.checked_add(n)))
                .and_then(|sn| custom_len.checked_mul(8).and_then(|c| sn.checked_add(c)));
            let fits = exact.is_some_and(|peer_bytes| {
                peer_bytes <= MAX_HOLDINGS_BYTES_PER_PEER
                    && other_peers_bytes
                        .checked_add(peer_bytes)
                        .is_some_and(|t| t <= MAX_HOLDINGS_BYTES_TOTAL)
            });
            assert!(!fits);
        }

        // Arbitrary ceilings (including usize::MAX): checked sum never wraps around to admit.
        let peer_bytes: usize = kani::any();
        let per_peer_limit: usize = kani::any();
        let total_limit: usize = kani::any();
        if holdings_within_ceilings(peer_bytes, other_peers_bytes, per_peer_limit, total_limit) {
            assert!(peer_bytes <= per_peer_limit);
            assert!(other_peers_bytes <= total_limit);
            assert!(peer_bytes <= total_limit - other_peers_bytes);
        }
    }
}
