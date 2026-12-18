//! The RESPONDER DERIVATION LEDGER (TASK-229): the stateful enforcer of
//! [`peer_fabric::DeriveBudget`], the hashing analog of TASK-72's serve gate.
//!
//! ## What it defends
//!
//! Answering a peer's hold-query for a COLD path costs this node one
//! `nix-store --dump` + a whole-NAR BLAKE3 (see [`crate::availability`]). TASK-104
//! added a per-MESSAGE dump-COUNT cap (`MAX_BATCH_DERIVE_WORK`), but that is not a DoS
//! defence: a hostile peer picks the message boundaries (many small batches, or a
//! stream of single-key probes), so the real bound must be
//!
//!   1. in BYTES hashed, not dump COUNT (16 multi-GB dumps is still unbounded I/O), and
//!   2. per authenticated PEER AGGREGATE across messages, not per message, plus a
//!      GLOBAL ceiling as the Sybil floor (per-peer alone is bypassable by minting
//!      PeerIds).
//!
//! This ledger is that bound. It is consulted by [`crate::availability::AvailabilityIndex`]'s
//! RESPONDER answer path (`answer_batch_for_peer` / `answer_for_peer`) BEFORE any cold
//! dump, seeded by the path's NarSize queried WITHOUT dumping ([`crate::availability::NarDumper::nar_size`]).
//! An over-budget probe is REFUSED (answered `Absent`, the safe direction TASK-104
//! already takes - the asker falls back upstream, never a wrong byte), with NO dump.
//!
//! ## Data design (integers only, no floats - owner rule)
//!
//! State is a per-peer window plus one global window. A [`Window`] is `{start_millis,
//! bytes, dumps}` - all integers. Admission (a) rolls a window that has aged past
//! [`peer_fabric::DeriveBudget::window`] back to zero, (b) checks the GLOBAL byte
//! ceiling first (the backstop), (c) checks the per-peer byte AND dump ceilings, and
//! (d) only on success COMMITS the charge to both windows. A refusal commits nothing,
//! so a refused probe costs no budget (and no dump) - and (MED-7b) inserts no per-peer
//! entry, since the per-peer window is read on a COPY and only written back on commit.
//!
//! One primitive serves both callers ([`try_admit_work`](PeerDeriveLedger::try_admit_work), a single
//! atomic check-and-charge): the responder hold-query path charges before its synchronous dump, and
//! the libp2p SERVE path charges AT THE SPAWN of the two-pass `nix-store --dump` (TASK-297 HIGH-2:
//! CHARGE-AT-SPAWN, NEVER REFUND). There is no reserve/commit/release lifecycle: the charge is taken
//! at the point the regenerate work becomes INEVITABLE (the process spawn), and a half-close /
//! timeout / error at any later point leaves it charged - so cancellation timing (including a whole
//! small NAR completing inside the child's stdio buffer before a byte reaches the pipe) is irrelevant.
//! A charge that never happens (a request declined before the spawn) leaves no per-peer entry, so the
//! identity map still cannot grow under a declined-request flood (MED-7b).
//!
//! Time is read through a [`MonotonicClock`] seam so a test drives the window
//! deterministically; production uses [`SystemClock`] (an `Instant` rendered as
//! integer milliseconds since ledger creation). Never wall-clock - only a monotonic
//! delta, so a clock step cannot open the gate.
//!
//! ## What it is NOT
//!
//! It is not a full Sybil defence (TASK-205 owns per-subnet/rate-of-new-identity
//! accounting); the global ceiling is only the responder's own last line. It does not
//! bound WARM answers - a key already derived costs no dump, so it draws no budget,
//! exactly as the serve gate only charges bytes actually served.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

use peer_fabric::DeriveBudget;

use crate::transport::NodeId;
// The monotonic clock seam + window clamp + expiry test are the SHARED tumbling-window primitive
// (TASK-299 extracted them from here into `crate::window`); re-exported below so this module's
// public API (`MonotonicClock`, `SystemClock`, `MIN_WINDOW_MS`) is unchanged for existing callers.
pub use crate::window::{MIN_WINDOW_MS, MonotonicClock, SystemClock};
use crate::window::{clamp_window, window_expired};

/// One TUMBLING accounting window: the bytes hashed and dumps taken since
/// `start_millis` (resets wholly at the boundary — up to 2x cap across it). Integers only.
#[derive(Debug, Clone, Copy)]
struct Window {
    /// The millisecond timestamp this window opened.
    start_millis: u64,
    /// NarSize bytes charged in this window so far.
    bytes: u64,
    /// Fresh dumps charged in this window so far.
    dumps: u32,
}

impl Window {
    fn opened_at(now: u64) -> Self {
        Window {
            start_millis: now,
            bytes: 0,
            dumps: 0,
        }
    }

    /// Reset to an empty window opened at `now` if the current one has aged past
    /// `window_millis`. Uses saturating subtraction so a monotonic clock can never
    /// underflow.
    ///
    /// TUMBLING (not sliding), stated honestly: this resets the WHOLE window to zero at
    /// the boundary, so the EFFECTIVE bound a peer can spend across a boundary is up to
    /// 2x the per-window cap (full cap just before the reset, full cap just after). The
    /// per-window ceilings are therefore a rate bound of `cap` per `window` in steady
    /// state with a `2*cap` transient at each boundary - NOT a hard `cap` over every
    /// sliding `window`. A true sliding window (bounding any window-length interval to
    /// `cap`) is a follow-up (TASK-243); the tumbling bound is sufficient as a
    /// coarse DoS rate-limit and is documented here so no caller assumes the tighter one.
    fn roll_if_expired(&mut self, now: u64, window_millis: u64) {
        if window_expired(self.start_millis, now, window_millis) {
            *self = Window::opened_at(now);
        }
    }
}

/// Pure four-ceiling check-and-commit over a global window and one peer window.
/// Rolls expired windows first, checks global bytes/dumps then per-peer bytes/dumps
/// using fail-closed `checked_add`, and mutates both windows only when all four
/// ceilings pass.
fn try_charge_windows(
    global: &mut Window,
    peer_window: &mut Window,
    budget: &DeriveBudget,
    now: u64,
    window_millis: u64,
    bytes: u64,
    dumps: u32,
) -> Result<(), DeriveAdmission> {
    global.roll_if_expired(now, window_millis);
    let global_bytes_after = match global.bytes.checked_add(bytes) {
        Some(sum) if sum <= budget.max_bytes_global_uncompressed_nar => sum,
        _ => return Err(DeriveAdmission::RefusedGlobal),
    };
    let global_dumps_after = match global.dumps.checked_add(dumps) {
        Some(sum) if sum <= budget.max_dumps_global => sum,
        _ => return Err(DeriveAdmission::RefusedGlobal),
    };

    peer_window.roll_if_expired(now, window_millis);
    let peer_bytes_after = match peer_window.bytes.checked_add(bytes) {
        Some(sum) if sum <= budget.max_bytes_per_peer_uncompressed_nar => sum,
        _ => return Err(DeriveAdmission::RefusedPerPeer),
    };
    let peer_dumps_after = match peer_window.dumps.checked_add(dumps) {
        Some(sum) if sum <= budget.max_dumps_per_peer => sum,
        _ => return Err(DeriveAdmission::RefusedPerPeer),
    };

    global.bytes = global_bytes_after;
    global.dumps = global_dumps_after;
    peer_window.bytes = peer_bytes_after;
    peer_window.dumps = peer_dumps_after;
    Ok(())
}

/// The verdict of [`PeerDeriveLedger::try_admit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeriveAdmission {
    /// The dump is admitted; the charge has been COMMITTED to both the per-peer and
    /// the global window.
    Admitted,
    /// Refused because this peer's per-peer byte OR dump ceiling would be exceeded.
    /// Nothing was charged.
    RefusedPerPeer,
    /// Refused because the GLOBAL byte ceiling (the Sybil floor) would be exceeded.
    /// Nothing was charged.
    RefusedGlobal,
}

impl DeriveAdmission {
    /// Whether the dump may proceed.
    pub fn is_admitted(self) -> bool {
        matches!(self, DeriveAdmission::Admitted)
    }
}

/// The per-peer map size at/above which [`LedgerState::evict_expired`] reclaims entries whose
/// window has fully elapsed. A flood of freshly-minted PeerIds is already bounded WITHIN a window
/// by the GLOBAL ceilings (a peer refused by the global backstop is never inserted), but across
/// window ROLLS the stale entries would otherwise accumulate unbounded; this bounds the resident
/// identity set to roughly (threshold + one window's admitted peers). An expired entry's bytes and
/// dumps are already zero, so removing it changes no admission decision (TASK-297 MED-7b).
const EVICT_SWEEP_THRESHOLD: usize = 1024;

/// Mutable state behind the ledger mutex: the global window plus one window per peer.
#[derive(Debug, Default)]
struct LedgerState {
    global: Option<Window>,
    per_peer: HashMap<NodeId, Window>,
    /// One entry per resident peer. All windows have the same duration, so
    /// ordering by start avoids overflowing an absolute expiry deadline.
    by_start: BTreeSet<(u64, NodeId)>,
    #[cfg(test)]
    eviction_visits: usize,
}

impl LedgerState {
    /// Inspect only expired windows and at most one live window. Requests can
    /// sample the clock before taking the lock, so insertion order alone does
    /// not establish which window expires first.
    fn evict_expired(&mut self, now: u64, window_millis: u64) {
        if self.per_peer.len() < EVICT_SWEEP_THRESHOLD {
            return;
        }
        while let Some(&(start, peer)) = self.by_start.first() {
            #[cfg(test)]
            {
                self.eviction_visits += 1;
            }
            if !window_expired(start, now, window_millis) {
                break;
            }
            self.by_start.pop_first();
            self.per_peer.remove(&peer);
        }
    }

    fn commit_peer(&mut self, peer: NodeId, window: Window) {
        if let Some(old) = self.per_peer.insert(peer, window) {
            if old.start_millis == window.start_millis {
                return;
            }
            // A peer may roll its own window below the reclamation threshold.
            self.by_start.remove(&(old.start_millis, peer));
        }
        self.by_start.insert((window.start_millis, peer));
    }
}

/// The stateful per-peer + global derivation enforcer (TASK-229). Constructed once per
/// responder from a [`DeriveBudget`] (its integer policy numbers, sourced from the
/// TASK-120 `ResourceCaps`), then SHARED (behind its own interior mutex) across every
/// hold-query answer, so a peer's usage accrues ACROSS the messages it sends.
///
/// [`unlimited`](Self::unlimited) builds a ledger that admits everything - the LOCAL
/// self-probe path ([`crate::availability::AvailabilityIndex::hold`] used by
/// `claim`/`publish`/post-fetch learning) is node-initiated, not peer-driven, and must
/// always answer truthfully, so it is never bounded.
pub struct PeerDeriveLedger {
    budget: DeriveBudget,
    /// `false` for the local/self-probe ledger (admits everything, charges nothing).
    enforced: bool,
    clock: Box<dyn MonotonicClock>,
    state: Mutex<LedgerState>,
}

impl std::fmt::Debug for PeerDeriveLedger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerDeriveLedger")
            .field("budget", &self.budget)
            .field("enforced", &self.enforced)
            .finish_non_exhaustive()
    }
}

impl PeerDeriveLedger {
    /// An ENFORCING ledger over `budget`, reading time from the production
    /// [`SystemClock`].
    pub fn new(budget: DeriveBudget) -> Self {
        Self::with_clock(budget, Box::new(SystemClock::new()))
    }

    /// An enforcing ledger over `budget` reading time from `clock` (tests inject a
    /// manual clock to drive window roll-over deterministically).
    ///
    /// FAIL-CLOSED window clamp: a zero or sub-[`MIN_WINDOW_MS`] window is clamped UP to
    /// the floor, because a sub-millisecond window rolls on every admission and silently
    /// disables aggregation (the per-peer bound would collapse to per-message). The
    /// clamp is reflected in the stored [`budget`](Self::budget), so the reported window
    /// is the one actually enforced - never a value that looks tighter than it is.
    pub fn with_clock(mut budget: DeriveBudget, clock: Box<dyn MonotonicClock>) -> Self {
        budget.window = clamp_window(budget.window);
        PeerDeriveLedger {
            budget,
            enforced: true,
            clock,
            state: Mutex::new(LedgerState::default()),
        }
    }

    /// A ledger that admits everything and charges nothing: the LOCAL self-probe path,
    /// which is never peer-attributed and must always answer truthfully.
    pub fn unlimited() -> Self {
        PeerDeriveLedger {
            budget: DeriveBudget::default(),
            enforced: false,
            clock: Box::new(SystemClock::new()),
            state: Mutex::new(LedgerState::default()),
        }
    }

    /// The integer policy numbers this ledger enforces.
    pub fn budget(&self) -> DeriveBudget {
        self.budget
    }

    /// Ask permission to spend one fresh dump of `nar_size` UNCOMPRESSED NAR bytes on
    /// behalf of the authenticated `peer`. On [`DeriveAdmission::Admitted`] the charge
    /// is COMMITTED to both the per-peer and global windows; a refusal charges nothing.
    ///
    /// Order matters and is deliberate: the GLOBAL ceiling is checked (and would refuse)
    /// FIRST, because it is the backstop that must hold even when a single peer is still
    /// under its own cap; then the per-peer byte and dump ceilings. A single call to a
    /// non-enforcing ([`unlimited`](Self::unlimited)) ledger is always `Admitted`.
    ///
    /// Overflow is fail-CLOSED: an accumulation that would overflow the `u64` byte or
    /// `u32` dump accumulator is treated as OVER-cap and REFUSED (via `checked_add`),
    /// never wrapped and never saturated-equal-to a `MAX` cap (which a `>` test would
    /// then wrongly admit). A cap set to `u64::MAX`/`u32::MAX` therefore still refuses
    /// mathematically-over-cap work rather than admitting it.
    pub fn try_admit(&self, peer: &NodeId, nar_size: u64) -> DeriveAdmission {
        self.try_admit_work(peer, nar_size, 1)
    }

    /// The generalised charge (TASK-297): ask permission to spend `dumps` fresh dump EXECUTIONS
    /// totalling `bytes` UNCOMPRESSED NAR bytes on behalf of `peer`, and commit atomically on
    /// admission. `try_admit` is the `dumps == 1` case the responder hold-query path uses (one
    /// dump per answer); the libp2p SERVE path charges `dumps == 2` because a `/nar/4` serve
    /// regenerates the source TWICE (bao pass-1 outboard + pass-2 authenticate), so the honest
    /// work bound is two executions and twice the bytes - see `fabric_libp2p`'s `SERVE_DUMP_PASSES`.
    ///
    /// FOUR ceilings, GLOBAL first (the Sybil floor, checked before any per-peer state is touched so
    /// a global refusal inserts no per-peer entry): global BYTES, global DUMPS (the dump-count Sybil
    /// floor - without it, rotating PeerIds serving tiny NARs defeat the per-peer dump cap), then
    /// per-peer BYTES and per-peer DUMPS. Every accumulation is `checked_add` fail-CLOSED (an
    /// overflow is treated as over-cap and REFUSED, never wrapped/saturated-then-admitted). A refusal
    /// at ANY ceiling commits NOTHING. A non-enforcing ([`unlimited`](Self::unlimited)) ledger always
    /// admits.
    pub fn try_admit_work(&self, peer: &NodeId, bytes: u64, dumps: u32) -> DeriveAdmission {
        if !self.enforced {
            return DeriveAdmission::Admitted;
        }
        let now = self.clock.now_millis();
        let window_millis = self.budget.window.as_millis().min(u64::MAX as u128) as u64;
        let mut state = self.state.lock().expect("derive-ledger mutex");
        state.evict_expired(now, window_millis);
        match self.charge_locked(&mut state, now, window_millis, peer, bytes, dumps) {
            Ok(()) => DeriveAdmission::Admitted,
            Err(reason) => reason,
        }
    }

    /// The shared four-ceiling admission-and-commit, holding `state`'s lock. On success COMMITS the
    /// charge to both windows. On refusal returns the reason and charges NOTHING - and, MED-7b,
    /// inserts NO per-peer entry (the per-peer window is read/rolled on a COPY and only written back
    /// on commit), so a refused-per-peer flood cannot grow the identity map.
    ///
    /// Order is deliberate: the GLOBAL ceilings (the Sybil floor) are checked FIRST, so a global
    /// refusal touches no per-peer state. Every accumulation is `checked_add` fail-CLOSED (an
    /// overflow is over-cap and REFUSED, never wrapped/saturated-then-admitted).
    fn charge_locked(
        &self,
        state: &mut LedgerState,
        now: u64,
        window_millis: u64,
        peer: &NodeId,
        bytes: u64,
        dumps: u32,
    ) -> Result<(), DeriveAdmission> {
        let global = state.global.get_or_insert_with(|| Window::opened_at(now));
        // Per-peer: read a COPY so a REFUSAL inserts nothing (MED-7b). Only a committed
        // charge writes the entry back.
        let mut peer_window = state
            .per_peer
            .get(peer)
            .copied()
            .unwrap_or_else(|| Window::opened_at(now));
        try_charge_windows(
            global,
            &mut peer_window,
            &self.budget,
            now,
            window_millis,
            bytes,
            dumps,
        )?;
        state.commit_peer(*peer, peer_window);
        Ok(())
    }

    /// The GLOBAL window's `(bytes_used, cap)` for the operator surface (used/CAP),
    /// resetting an expired window to zero first so a stale figure is never reported. An
    /// AGGREGATE integer with no per-peer identifier - safe to expose without leaking a
    /// peer-behaviour channel (mirrors how `announce_budget` reports a single figure).
    pub fn global_bytes_used(&self) -> u64 {
        if !self.enforced {
            return 0;
        }
        let now = self.clock.now_millis();
        let window_millis = self.budget.window.as_millis().min(u64::MAX as u128) as u64;
        let mut state = self.state.lock().expect("derive-ledger mutex");
        let global = state.global.get_or_insert_with(|| Window::opened_at(now));
        global.roll_if_expired(now, window_millis);
        global.bytes
    }

    /// The global byte ceiling (the reported CAP).
    pub fn global_bytes_cap(&self) -> u64 {
        self.budget.max_bytes_global_uncompressed_nar
    }

    /// The number of per-peer identities currently resident (test-only observability for the
    /// eviction bound; not an operator surface - a per-peer count is not disclosed).
    #[cfg(test)]
    fn per_peer_len(&self) -> usize {
        self.state
            .lock()
            .expect("derive-ledger mutex")
            .per_peer
            .len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    /// A manually-advanced clock so window roll-over is deterministic.
    #[derive(Clone, Default)]
    pub struct ManualClock(Arc<AtomicU64>);

    impl ManualClock {
        fn advance(&self, ms: u64) {
            self.0.fetch_add(ms, Ordering::SeqCst);
        }
    }

    impl MonotonicClock for ManualClock {
        fn now_millis(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    fn peer(tag: u8) -> NodeId {
        NodeId::from_bytes([tag; 32])
    }

    fn budget(per_peer_bytes: u64, per_peer_dumps: u32, global_bytes: u64) -> DeriveBudget {
        DeriveBudget {
            max_bytes_per_peer_uncompressed_nar: per_peer_bytes,
            max_dumps_per_peer: per_peer_dumps,
            max_bytes_global_uncompressed_nar: global_bytes,
            // Global dump ceiling generous by default so these cases isolate the OTHER bound they
            // exercise; the dedicated global-dump test below sets it tight.
            max_dumps_global: u32::MAX,
            window: Duration::from_secs(60),
        }
    }

    #[test]
    fn per_peer_byte_ceiling_refuses_and_charges_nothing() {
        let clock = ManualClock::default();
        let ledger =
            PeerDeriveLedger::with_clock(budget(100, 1000, 1_000_000), Box::new(clock.clone()));
        let p = peer(1);
        assert_eq!(ledger.try_admit(&p, 60), DeriveAdmission::Admitted);
        // 60 + 60 = 120 > 100: refused, nothing charged.
        assert_eq!(ledger.try_admit(&p, 60), DeriveAdmission::RefusedPerPeer);
        // A smaller probe that fits the remaining 40 is still admitted (the refusal
        // charged nothing, so 40 bytes remain).
        assert_eq!(ledger.try_admit(&p, 40), DeriveAdmission::Admitted);
        assert_eq!(ledger.try_admit(&p, 1), DeriveAdmission::RefusedPerPeer);
    }

    #[test]
    fn per_peer_dump_count_ceiling_bounds_many_small_nars() {
        let ledger = PeerDeriveLedger::with_clock(
            budget(1_000_000, 3, 1_000_000),
            Box::new(ManualClock::default()),
        );
        let p = peer(2);
        for _ in 0..3 {
            assert_eq!(ledger.try_admit(&p, 1), DeriveAdmission::Admitted);
        }
        // 4th small dump exceeds the count cap even though bytes are tiny.
        assert_eq!(ledger.try_admit(&p, 1), DeriveAdmission::RefusedPerPeer);
    }

    #[test]
    fn per_peer_windows_are_independent_across_peers() {
        let ledger = PeerDeriveLedger::with_clock(
            budget(100, 1000, 1_000_000),
            Box::new(ManualClock::default()),
        );
        // Peer 1 exhausts its byte window; peer 2 is unaffected.
        assert_eq!(ledger.try_admit(&peer(1), 100), DeriveAdmission::Admitted);
        assert_eq!(
            ledger.try_admit(&peer(1), 1),
            DeriveAdmission::RefusedPerPeer
        );
        assert_eq!(ledger.try_admit(&peer(2), 100), DeriveAdmission::Admitted);
    }

    #[test]
    fn window_rolls_over_and_resets_usage() {
        let clock = ManualClock::default();
        let ledger =
            PeerDeriveLedger::with_clock(budget(100, 1000, 1_000_000), Box::new(clock.clone()));
        let p = peer(3);
        assert_eq!(ledger.try_admit(&p, 100), DeriveAdmission::Admitted);
        assert_eq!(ledger.try_admit(&p, 1), DeriveAdmission::RefusedPerPeer);
        // Advance past the 60s window: usage resets.
        clock.advance(60_000);
        assert_eq!(ledger.try_admit(&p, 100), DeriveAdmission::Admitted);
    }

    #[test]
    fn global_ceiling_bites_across_distinct_peers() {
        // Per-peer generous, global tight: many distinct peers still bounded.
        let ledger = PeerDeriveLedger::with_clock(
            budget(1_000_000, 1000, 250),
            Box::new(ManualClock::default()),
        );
        assert_eq!(ledger.try_admit(&peer(1), 100), DeriveAdmission::Admitted);
        assert_eq!(ledger.try_admit(&peer(2), 100), DeriveAdmission::Admitted);
        // Global is at 200; a third distinct peer's 100 would make 300 > 250.
        assert_eq!(
            ledger.try_admit(&peer(3), 100),
            DeriveAdmission::RefusedGlobal
        );
        // A smaller probe that fits the remaining 50 global bytes is admitted.
        assert_eq!(ledger.try_admit(&peer(4), 50), DeriveAdmission::Admitted);
    }

    #[test]
    fn global_refusal_charges_no_per_peer_budget() {
        let ledger = PeerDeriveLedger::with_clock(
            budget(1_000_000, 1000, 150),
            Box::new(ManualClock::default()),
        );
        assert_eq!(ledger.try_admit(&peer(1), 100), DeriveAdmission::Admitted);
        // Peer 2 refused by GLOBAL (100+100 > 150); its per-peer window must be untouched.
        assert_eq!(
            ledger.try_admit(&peer(2), 100),
            DeriveAdmission::RefusedGlobal
        );
        // After the global frees up (window roll), peer 2 can spend its full per-peer cap
        // with no residual charge from the refused attempt.
        assert_eq!(ledger.global_bytes_used(), 100);
    }

    #[test]
    fn try_admit_work_charges_all_dumps_and_bytes_atomically() {
        // The serve path charges dumps==2 (two-pass regeneration). A single work charge of 2 dumps
        // and 2*L bytes must consume BOTH the dump-count and the byte budget as one unit.
        let ledger = PeerDeriveLedger::with_clock(
            budget(200, 4, 1_000_000),
            Box::new(ManualClock::default()),
        );
        let p = peer(1);
        // 2 dumps of 60 bytes each = 120 bytes, 2 dumps. Under 200 bytes / 4 dumps: admitted.
        assert_eq!(ledger.try_admit_work(&p, 120, 2), DeriveAdmission::Admitted);
        // A second 2-dump/120-byte charge: bytes 240 > 200 -> RefusedPerPeer, nothing charged.
        assert_eq!(
            ledger.try_admit_work(&p, 120, 2),
            DeriveAdmission::RefusedPerPeer
        );
        // The refusal charged nothing: a small 1-dump/40-byte charge still fits the remaining 80.
        assert_eq!(ledger.try_admit_work(&p, 40, 1), DeriveAdmission::Admitted);
        // global reflects only the two admitted charges: 120 + 40 = 160.
        assert_eq!(ledger.global_bytes_used(), 160);
    }

    #[test]
    fn per_peer_dump_count_counts_multi_dump_work() {
        // dumps==2 per call against a per-peer dump cap of 3: the first 2-dump charge is admitted
        // (2 <= 3), the second would be 4 > 3 -> refused on the DUMP count even though bytes are tiny.
        let ledger = PeerDeriveLedger::with_clock(
            budget(1_000_000, 3, 1_000_000),
            Box::new(ManualClock::default()),
        );
        let p = peer(2);
        assert_eq!(ledger.try_admit_work(&p, 1, 2), DeriveAdmission::Admitted);
        assert_eq!(
            ledger.try_admit_work(&p, 1, 2),
            DeriveAdmission::RefusedPerPeer
        );
    }

    #[test]
    fn global_dump_ceiling_bounds_a_rotating_peerid_flood_of_tiny_nars() {
        // MED-7a: many DISTINCT peers each serving a TINY NAR stay under the global BYTE ceiling but
        // must be bounded by the global DUMP ceiling. Per-peer generous; global bytes generous;
        // global dumps tight at 2.
        let mut b = budget(1_000_000, 1000, 1_000_000);
        b.max_dumps_global = 2;
        let ledger = PeerDeriveLedger::with_clock(b, Box::new(ManualClock::default()));
        // Two distinct peers each spend one tiny dump: global dumps -> 2.
        assert_eq!(
            ledger.try_admit_work(&peer(1), 1, 1),
            DeriveAdmission::Admitted
        );
        assert_eq!(
            ledger.try_admit_work(&peer(2), 1, 1),
            DeriveAdmission::Admitted
        );
        // A third freshly-minted identity, still tiny bytes, is refused by the GLOBAL dump ceiling -
        // rotating PeerIds no longer defeats the per-peer dump cap.
        assert_eq!(
            ledger.try_admit_work(&peer(3), 1, 1),
            DeriveAdmission::RefusedGlobal
        );
    }

    #[test]
    fn perf50_live_rotating_identities_require_linear_eviction_work() {
        let clock = ManualClock::default();
        let ledger = PeerDeriveLedger::with_clock(
            budget(u64::MAX, u32::MAX, u64::MAX),
            Box::new(clock.clone()),
        );
        let count = EVICT_SWEEP_THRESHOLD + 128;
        for i in 0..count {
            let mut id = [0; 32];
            id[..8].copy_from_slice(&(i as u64).to_le_bytes());
            assert!(ledger.try_admit(&NodeId::from_bytes(id), 1).is_admitted());
        }
        assert_eq!(ledger.per_peer_len(), count);
        clock.advance(60_000);
        assert!(ledger.try_admit(&peer(255), 1).is_admitted());
        assert_eq!(ledger.per_peer_len(), 1);
        let visits = ledger.state.lock().unwrap().eviction_visits;
        assert!(visits >= count, "expiry sweep was not counted");
        assert!(
            visits <= 3 * count,
            "{visits} eviction visits for {count} identities"
        );
    }

    #[test]
    fn perf50_global_refusals_do_not_rescan_live_windows() {
        let mut b = budget(u64::MAX, u32::MAX, u64::MAX);
        b.max_dumps_global = EVICT_SWEEP_THRESHOLD as u32;
        let ledger = PeerDeriveLedger::with_clock(b, Box::new(ManualClock::default()));
        for i in 0..EVICT_SWEEP_THRESHOLD {
            let mut id = [0; 32];
            id[..8].copy_from_slice(&(i as u64).to_le_bytes());
            assert!(ledger.try_admit(&NodeId::from_bytes(id), 1).is_admitted());
        }
        // Allow a first sweep when crossing the threshold.
        assert_eq!(
            ledger.try_admit(&peer(255), 1),
            DeriveAdmission::RefusedGlobal
        );
        let before = ledger.state.lock().unwrap().eviction_visits;
        for i in 1..=64 {
            assert_eq!(
                ledger.try_admit(&peer(i), 1),
                DeriveAdmission::RefusedGlobal
            );
        }
        assert_eq!(ledger.per_peer_len(), EVICT_SWEEP_THRESHOLD);
        let visits = ledger.state.lock().unwrap().eviction_visits - before;
        assert!(visits <= 64, "{visits} eviction visits on 64 refusals");
    }

    #[test]
    fn perf50_staggered_expiry_preserves_rolled_windows_under_clock_skew() {
        let clock = ManualClock::default();
        let ledger =
            PeerDeriveLedger::with_clock(budget(u64::MAX, 1, u64::MAX), Box::new(clock.clone()));
        let active = peer(255);
        assert!(ledger.try_admit(&active, 1).is_admitted());
        clock.advance(60_000);
        assert!(ledger.try_admit(&active, 1).is_admitted());

        // Simulate older clock samples reaching the mutex after the rollover.
        clock.0.store(30_000, Ordering::SeqCst);
        for i in 0..EVICT_SWEEP_THRESHOLD {
            let mut id = [0; 32];
            id[..8].copy_from_slice(&(i as u64).to_le_bytes());
            assert!(ledger.try_admit(&NodeId::from_bytes(id), 1).is_admitted());
        }
        clock.advance(60_000);
        assert_eq!(
            ledger.try_admit(&active, 1),
            DeriveAdmission::RefusedPerPeer
        );
        assert_eq!(ledger.per_peer_len(), 1);
        assert_eq!(ledger.state.lock().unwrap().by_start.len(), 1);
        clock.advance(30_000);
        assert!(ledger.try_admit(&active, 1).is_admitted());
        assert_eq!(ledger.state.lock().unwrap().by_start.len(), 1);
    }

    #[test]
    fn stale_identities_are_evicted_across_window_rolls() {
        // MED-7b: fill the map past the sweep threshold with peers from window 0, advance a full
        // window, then a fresh admit triggers the sweep and reclaims the now-expired entries.
        let clock = ManualClock::default();
        // Generous ceilings so insertion is never globally refused while we fill the map.
        let ledger = PeerDeriveLedger::with_clock(
            budget(u64::MAX, u32::MAX, u64::MAX),
            Box::new(clock.clone()),
        );
        for i in 0..(EVICT_SWEEP_THRESHOLD as u64 + 8) {
            let mut id = [0u8; 32];
            id[..8].copy_from_slice(&i.to_le_bytes());
            assert!(
                ledger
                    .try_admit_work(&NodeId::from_bytes(id), 1, 1)
                    .is_admitted()
            );
        }
        assert!(
            ledger.per_peer_len() > EVICT_SWEEP_THRESHOLD,
            "the map filled past the sweep threshold before any window elapsed"
        );
        // Advance a full window so every existing entry is now expired, then admit ONE fresh peer.
        clock.advance(60_000);
        let mut fresh = [0u8; 32];
        fresh[0] = 0xEE;
        assert!(
            ledger
                .try_admit_work(&NodeId::from_bytes(fresh), 1, 1)
                .is_admitted()
        );
        // The sweep reclaimed the expired identities: the map is now small, not unbounded.
        assert!(
            ledger.per_peer_len() <= 1,
            "expired identities must be evicted across a window roll; map still has {}",
            ledger.per_peer_len()
        );
    }

    #[test]
    fn refused_per_peer_on_first_request_inserts_no_map_entry() {
        // MED-7b (unconditional map bound): a FRESH identity whose single request exceeds the
        // per-peer byte cap is refused and inserts NO per-peer entry, so a rotating refused-per-peer
        // flood cannot grow the identity map.
        let ledger = PeerDeriveLedger::with_clock(
            budget(100, 1000, 1_000_000),
            Box::new(ManualClock::default()),
        );
        assert_eq!(
            ledger.try_admit_work(&peer(1), 200, 1),
            DeriveAdmission::RefusedPerPeer
        );
        assert_eq!(
            ledger.per_peer_len(),
            0,
            "a per-peer refusal on a fresh identity must insert no map entry (MED-7b)"
        );
        // Contrast: an ADMITTED request DOES insert its window.
        assert_eq!(
            ledger.try_admit_work(&peer(2), 50, 1),
            DeriveAdmission::Admitted
        );
        assert_eq!(ledger.per_peer_len(), 1);
    }

    #[test]
    fn unlimited_ledger_admits_everything() {
        let ledger = PeerDeriveLedger::unlimited();
        for _ in 0..10_000 {
            assert_eq!(
                ledger.try_admit(&peer(9), u64::MAX / 2),
                DeriveAdmission::Admitted
            );
        }
        assert_eq!(ledger.global_bytes_used(), 0);
    }

    /// codex fix B (MAX-cap boundary, fail-closed): with a `u64::MAX` global cap, work
    /// that OVERFLOWS the accumulator is REFUSED, not admitted. MUTATION: revert the
    /// `checked_add`/`<=` admission to `saturating_add` + `>` and the second probe
    /// saturates to `u64::MAX`, which is NOT `> u64::MAX`, so it is wrongly admitted -
    /// reddening the `RefusedGlobal` assertion below.
    #[test]
    fn overflow_of_the_accumulator_is_refused_not_admitted_at_max_cap() {
        // GLOBAL cap at the u64 ceiling: only an accumulator OVERFLOW can refuse - and it
        // must, or a MAX cap would silently mean "unlimited".
        let ledger = PeerDeriveLedger::with_clock(
            budget(u64::MAX, 1000, u64::MAX),
            Box::new(ManualClock::default()),
        );
        // First near-MAX probe fits exactly under the MAX cap (no overflow).
        assert_eq!(
            ledger.try_admit(&peer(1), u64::MAX - 1),
            DeriveAdmission::Admitted
        );
        // The next probe would overflow the u64 accumulator: fail-CLOSED -> refused,
        // never wrapped, never saturated-equal-to the MAX cap and then admitted.
        assert_eq!(
            ledger.try_admit(&peer(2), 100),
            DeriveAdmission::RefusedGlobal
        );
        assert_eq!(
            ledger.global_bytes_used(),
            u64::MAX - 1,
            "no wrap on refusal"
        );
    }

    /// codex fix A (window fail-closed): a zero (or sub-`MIN_WINDOW_MS`) window is clamped
    /// UP at construction, so aggregation still happens - it does NOT silently reset on
    /// every admission. MUTATION: drop the `clamp_window` call in `with_clock` and, with a
    /// clock that advances 1 ms between calls, the window (0 ms) rolls on the SECOND
    /// admission, so the per-peer cap never bites and the second probe is (wrongly)
    /// Admitted - reddening the `RefusedPerPeer` assertion.
    #[test]
    fn zero_window_is_clamped_not_silently_disabling_aggregation() {
        let clock = ManualClock::default();
        let ledger = PeerDeriveLedger::with_clock(
            DeriveBudget {
                max_bytes_per_peer_uncompressed_nar: 100,
                max_dumps_per_peer: 1000,
                max_bytes_global_uncompressed_nar: 1_000_000,
                max_dumps_global: u32::MAX,
                window: Duration::ZERO, // hostile/degenerate: would disable aggregation
            },
            Box::new(clock.clone()),
        );
        // The stored window reflects the clamp (honest reporting), never 0.
        assert_eq!(
            ledger.budget().window,
            Duration::from_millis(MIN_WINDOW_MS),
            "a zero window must be clamped UP to the floor, not stored as 0"
        );
        let p = peer(7);
        assert_eq!(ledger.try_admit(&p, 60), DeriveAdmission::Admitted);
        // Advance well within the clamped window; aggregation MUST still hold.
        clock.advance(10);
        assert_eq!(
            ledger.try_admit(&p, 60),
            DeriveAdmission::RefusedPerPeer,
            "a clamped window must still aggregate across admissions, not reset each call"
        );
        // Only after the CLAMPED window elapses does usage reset.
        clock.advance(MIN_WINDOW_MS);
        assert_eq!(ledger.try_admit(&p, 60), DeriveAdmission::Admitted);
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;
    use std::time::Duration;

    #[kani::proof]
    fn proof_derive_window_charge_never_wraps_or_exceeds_caps() {
        let now: u64 = kani::any();
        let window_millis: u64 = kani::any();
        kani::assume(window_millis >= MIN_WINDOW_MS);

        let mut global = Window {
            start_millis: kani::any(),
            bytes: kani::any(),
            dumps: kani::any(),
        };
        let mut peer_window = Window {
            start_millis: kani::any(),
            bytes: kani::any(),
            dumps: kani::any(),
        };
        kani::assume(!window_expired(global.start_millis, now, window_millis));
        kani::assume(!window_expired(
            peer_window.start_millis,
            now,
            window_millis,
        ));

        let budget = DeriveBudget {
            max_bytes_per_peer_uncompressed_nar: kani::any(),
            max_dumps_per_peer: kani::any(),
            max_bytes_global_uncompressed_nar: kani::any(),
            max_dumps_global: kani::any(),
            window: Duration::from_millis(MIN_WINDOW_MS),
        };

        let bytes1: u64 = kani::any();
        let dumps1: u32 = kani::any();

        let orig_global = global;
        let orig_peer = peer_window;
        let exact_gb = u128::from(orig_global.bytes) + u128::from(bytes1);
        let exact_gd = u128::from(orig_global.dumps) + u128::from(dumps1);
        let exact_pb = u128::from(orig_peer.bytes) + u128::from(bytes1);
        let exact_pd = u128::from(orig_peer.dumps) + u128::from(dumps1);

        match try_charge_windows(
            &mut global,
            &mut peer_window,
            &budget,
            now,
            window_millis,
            bytes1,
            dumps1,
        ) {
            Ok(()) => {
                assert_eq!(u128::from(global.bytes), exact_gb);
                assert_eq!(u128::from(global.dumps), exact_gd);
                assert_eq!(u128::from(peer_window.bytes), exact_pb);
                assert_eq!(u128::from(peer_window.dumps), exact_pd);
                assert!(exact_gb <= u128::from(budget.max_bytes_global_uncompressed_nar));
                assert!(exact_gd <= u128::from(budget.max_dumps_global));
                assert!(exact_pb <= u128::from(budget.max_bytes_per_peer_uncompressed_nar));
                assert!(exact_pd <= u128::from(budget.max_dumps_per_peer));
                assert!(global.bytes >= orig_global.bytes);
                assert!(peer_window.bytes >= orig_peer.bytes);
            }
            Err(DeriveAdmission::RefusedGlobal) => {
                assert_eq!(global.bytes, orig_global.bytes);
                assert_eq!(global.dumps, orig_global.dumps);
                assert_eq!(peer_window.bytes, orig_peer.bytes);
                assert_eq!(peer_window.dumps, orig_peer.dumps);
                assert!(
                    exact_gb > u128::from(budget.max_bytes_global_uncompressed_nar)
                        || exact_gd > u128::from(budget.max_dumps_global)
                );
            }
            Err(DeriveAdmission::RefusedPerPeer) => {
                assert_eq!(global.bytes, orig_global.bytes);
                assert_eq!(global.dumps, orig_global.dumps);
                assert_eq!(peer_window.bytes, orig_peer.bytes);
                assert_eq!(peer_window.dumps, orig_peer.dumps);
                assert!(exact_gb <= u128::from(budget.max_bytes_global_uncompressed_nar));
                assert!(exact_gd <= u128::from(budget.max_dumps_global));
                assert!(
                    exact_pb > u128::from(budget.max_bytes_per_peer_uncompressed_nar)
                        || exact_pd > u128::from(budget.max_dumps_per_peer)
                );
            }
            Err(DeriveAdmission::Admitted) => unreachable!(),
        }

        // A second consecutive charge in the same window also never wraps past any cap.
        let bytes2: u64 = kani::any();
        let dumps2: u32 = kani::any();
        let prev_global = global;
        let prev_peer = peer_window;
        if try_charge_windows(
            &mut global,
            &mut peer_window,
            &budget,
            now,
            window_millis,
            bytes2,
            dumps2,
        )
        .is_ok()
        {
            assert_eq!(
                u128::from(global.bytes),
                u128::from(prev_global.bytes) + u128::from(bytes2)
            );
            assert_eq!(
                u128::from(peer_window.bytes),
                u128::from(prev_peer.bytes) + u128::from(bytes2)
            );
            assert!(global.bytes <= budget.max_bytes_global_uncompressed_nar);
            assert!(global.dumps <= budget.max_dumps_global);
            assert!(peer_window.bytes <= budget.max_bytes_per_peer_uncompressed_nar);
            assert!(peer_window.dumps <= budget.max_dumps_per_peer);
        } else {
            assert_eq!(global.bytes, prev_global.bytes);
            assert_eq!(global.dumps, prev_global.dumps);
            assert_eq!(peer_window.bytes, prev_peer.bytes);
            assert_eq!(peer_window.dumps, prev_peer.dumps);
        }
    }
}
