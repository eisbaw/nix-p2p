//! [`Libp2pServer`] - the libp2p [`NarServer`]: serve NARs to whoever asks over the
//! shared swarm's request-response protocol, admitting each request against a
//! [`ServeBudget`] BEFORE producing bytes, following TASK-150's serve-seam contract.
//!
//! ## The seam contract (TASK-150), realised on libp2p
//!
//!   * `serve(budget) -> ServeHandle`: the SUPPLIER is bound to this server at
//!     CONSTRUCTION (a substrate-internal [`Libp2pNarSupplier`], never crossing the
//!     `peer_fabric` seam), so `serve` carries only the budget. It installs a
//!     [`ServeGate`] on the running swarm worker and returns a [`ServeHandle`] whose
//!     `Drop` STOPS ADMITTING new requests.
//!   * Teardown is SYNCHRONOUS at the admission boundary: the handle's guard flips the
//!     gate's `active` flag on `Drop` AND clears the serve slot (both on the same Drop),
//!     so the very next inbound `/nar` stream is DROPPED pre-admission by the accept loop
//!     (a cleared slot is a MISSING gate — HIGH#1 fail-closed: a node with no gate cannot
//!     bound a serve response, so it declines rather than spawn an unbounded task), and the
//!     fetcher sees `Unavailable` and falls back to its next offer / upstream. The `active` flag remains the synchronous stop
//!     for any request that snapshots a still-installed-but-inactive gate (a race with the
//!     slot-clear, or a stale reference): that path answers `NotHeld`. The peer_fabric
//!     [`ServeHandle`] contract only promises "stops admitting new requests" (in-flight may
//!     drain), which either observable outcome satisfies; inline production this cycle means
//!     there is no lingering in-flight transfer to drain (TASK-157 adds off-worker streaming).
//!   * Admission (declared-size-before-produce, the task-72 GAP-1 peer-triggerable-OOM
//!     defense) lives in [`ServeGate::respond`], driven on the worker for each request.

use std::sync::atomic::AtomicU64;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use proc_supervisor::TaskSupervisorHandle;

use peer_fabric::{NarServer, ServeBudget, ServeError, ServeHandle};

use crate::nar::{Libp2pNarSupplier, ServeDeriveAdmission, ServeGate, ServeUploadShaper};
use crate::swarm::SwarmHandle;

/// The libp2p [`NarServer`]. Holds the swarm handle and the substrate-internal supplier
/// (bound at construction); each [`serve`](Libp2pServer::serve) installs a fresh
/// [`ServeGate`] under the given budget.
pub struct Libp2pServer {
    pub(crate) proof_dir: Option<crate::proof_cache::LockedDir>,
    handle: SwarmHandle,
    supplier: Arc<dyn Libp2pNarSupplier>,
    /// The supervisor OFF-loop [`crate::nar::NarSource::Process`] production runs under
    /// (TASK-193). Threaded into each [`ServeGate`] so a `nix-store --dump` rides in a
    /// killable, reaped-on-shutdown process group. [`TaskSupervisorHandle::disconnected`]
    /// disables Process serving (Memory-only servers pass it).
    supervisor: TaskSupervisorHandle,
    /// The per-authenticated-PeerId regenerate AMPLIFICATION cap (TASK-297) each
    /// [`serve`](Self::serve) session installs on its [`ServeGate`]. Interior-mutable + set
    /// ONCE at startup ([`set_derive_admission`](Self::set_derive_admission)) by the
    /// composition root BEFORE the first `serve()`, because the substrate-neutral seam builds
    /// the server (bound to its supplier) inside the fabric, while the budget - a
    /// `daemon_core::PeerDeriveLedger` the daemon owns - is known only above the seam. Absent
    /// (`OnceLock` empty) for a server no budget was wired onto (e.g. every in-process test),
    /// exactly the pre-TASK-297 behaviour.
    derive_admission: OnceLock<Arc<dyn ServeDeriveAdmission>>,
    /// The node-wide serve-side EGRESS (upload-rate) shaper (TASK-299) each
    /// [`serve`](Self::serve) session installs on its [`ServeGate`]. Same interior-mutable,
    /// set-ONCE-before-first-serve lifecycle as [`derive_admission`](Self::derive_admission):
    /// the substrate-neutral seam builds the server inside the fabric, while the budget - a
    /// `daemon_core::UploadRateLedger` built from the active profile's frozen budget - is known
    /// only above the seam. Absent (`OnceLock` empty) for a server no upload budget was wired
    /// onto (every in-process test), which leaves the egress path unshaped exactly as before.
    upload_shaper: OnceLock<Arc<dyn ServeUploadShaper>>,
    /// The per-profile CONCURRENT-SERVE COUNT ceiling (`concurrent_serves_count`, TASK-120 AC#3)
    /// each [`serve`](Self::serve) session installs on its [`ServeGate`]. Same interior-mutable,
    /// set-ONCE-before-first-serve lifecycle as [`upload_shaper`](Self::upload_shaper): the count is
    /// the active profile's frozen value, known only above the seam. Absent (`OnceLock` empty) for a
    /// server no count was wired onto (every in-process test), which leaves serving count-unbounded
    /// (bounded only by the in-flight-byte ceiling + the Bao worker pool) exactly as before.
    serve_concurrency: OnceLock<u64>,
    /// The SHARED in-flight-serve COUNT the concurrent-serve ceiling reserves against (TASK-120 AC#3).
    /// Owned by the SERVER (minted once here), not per-gate, and threaded into EVERY
    /// [`serve`](Self::serve) session's [`ServeGate`], so the `concurrent_serves_count` ceiling holds
    /// ACROSS a teardown→re-serve HANDOFF: the old gate's live reservations and the successor gate's
    /// new admissions count against the SAME atomic, so the handoff cannot admit `2n` (codex P2). A
    /// per-gate counter (the earlier bug) reset to 0 on each session and let the handoff double the
    /// bound.
    serve_inflight_counter: Arc<AtomicU64>,
}

impl Libp2pServer {
    /// A server driving `handle`, producing bytes through `supplier`. Off-loop supervised
    /// Process production runs under `supervisor`; pass
    /// [`TaskSupervisorHandle::disconnected`] for a Memory-only server (TASK-193).
    pub fn new(
        handle: SwarmHandle,
        supplier: Arc<dyn Libp2pNarSupplier>,
        supervisor: TaskSupervisorHandle,
    ) -> Self {
        Libp2pServer {
            proof_dir: None,
            handle,
            supplier,
            supervisor,
            derive_admission: OnceLock::new(),
            upload_shaper: OnceLock::new(),
            serve_concurrency: OnceLock::new(),
            serve_inflight_counter: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Wire the per-profile CONCURRENT-SERVE COUNT ceiling (`concurrent_serves_count`, TASK-120
    /// AC#3) every subsequent [`serve`](Self::serve) session installs on its [`ServeGate`]. Called
    /// ONCE by the composition root at startup (via
    /// [`crate::Libp2pFabric::set_serve_concurrency`]) BEFORE the serve gate is activated, so the
    /// shipped provider bounds how many serves run at once. Idempotent-safe: a second call is
    /// ignored (the first wiring wins), never a panic.
    pub fn set_serve_concurrency(&self, max_concurrent_serves: u64) {
        let _ = self.serve_concurrency.set(max_concurrent_serves);
    }

    /// Wire the per-authenticated-PeerId regenerate AMPLIFICATION cap (TASK-297) every
    /// subsequent [`serve`](Self::serve) session installs on its [`ServeGate`]. Called ONCE by
    /// the composition root at startup (via [`crate::Libp2pFabric::set_serve_derive_admission`])
    /// BEFORE the serve gate is activated, so the shipped provider charges a hostile peer's
    /// repeated cold regenerates against the daemon's `PeerDeriveLedger`. Idempotent-safe: a
    /// second call is ignored (the first wiring wins), never a panic.
    pub fn set_derive_admission(&self, admission: Arc<dyn ServeDeriveAdmission>) {
        let _ = self.derive_admission.set(admission);
    }

    /// Wire the node-wide serve-side EGRESS (upload-rate) shaper (TASK-299) every subsequent
    /// [`serve`](Self::serve) session installs on its [`ServeGate`]. Called ONCE by the composition
    /// root at startup (via [`crate::Libp2pFabric::set_serve_upload_shaper`]) BEFORE the serve gate
    /// is activated, so the shipped provider bounds its compressed-wire egress. Idempotent-safe: a
    /// second call is ignored (the first wiring wins), never a panic.
    pub fn set_upload_shaper(&self, shaper: Arc<dyn ServeUploadShaper>) {
        let _ = self.upload_shaper.set(shaper);
    }
}

/// The serve teardown guard: dropping it STOPS the session admitting new requests.
/// Flipping the shared gate's `active` flag is the synchronous stop; the best-effort
/// worker uninstall just lets the worker drop its `Arc<ServeGate>`.
struct ServeTeardown {
    gate: Arc<ServeGate>,
    handle: SwarmHandle,
}

impl Drop for ServeTeardown {
    fn drop(&mut self) {
        // Synchronous, authoritative stop: a request on a stale gate snapshot sees
        // `active=false` and is answered NotHeld; once the slot below is cleared, new
        // streams are dropped pre-admission (no gate, HIGH#1).
        self.gate.stop();
        // Best-effort cleanup so a subsequent serve() replaces cleanly and the worker
        // drops its gate Arc. Non-blocking: safe to call from Drop. Carries THIS gate's
        // identity so a stale teardown cannot clobber a live successor session.
        self.handle
            .uninstall_serve_nonblocking(Arc::clone(&self.gate));
        tracing::debug!("fabric-libp2p: NAR serve session torn down (stopped admitting)");
    }
}

#[async_trait]
impl NarServer for Libp2pServer {
    async fn serve(&self, budget: ServeBudget) -> Result<ServeHandle, ServeError> {
        let mut gate = ServeGate::new(budget, Arc::clone(&self.supplier), self.supervisor.clone());
        gate.proof_dir = self.proof_dir.clone();
        // TASK-297: install the per-authenticated-PeerId regenerate amplification cap the
        // composition root wired (if any) onto THIS session's gate, so every inbound Process
        // regenerate is charged against it. Absent on a server no budget was wired onto.
        if let Some(admission) = self.derive_admission.get() {
            gate = gate.with_derive_admission(Arc::clone(admission));
        }
        // TASK-299: install the node-wide upload-rate egress shaper the composition root wired (if
        // any) onto THIS session's gate, so every inbound serve is bounded against this node's
        // per-window compressed-wire egress budget. Absent on a server no upload budget was wired onto.
        if let Some(shaper) = self.upload_shaper.get() {
            gate = gate.with_upload_shaper(Arc::clone(shaper));
        }
        // TASK-120 AC#3: install the per-profile concurrent-serve COUNT ceiling the composition root
        // wired (if any) onto THIS session's gate, so at most `concurrent_serves_count` serves run at
        // once. Absent on a server no count was wired onto (every in-process test gate).
        if let Some(n) = self.serve_concurrency.get() {
            // Share the SERVER-owned counter (not a per-gate one), so the ceiling holds across a
            // teardown→re-serve handoff — the successor gate sees the predecessor's live reservations.
            gate = gate.with_serve_concurrency(*n, Arc::clone(&self.serve_inflight_counter));
        }
        let gate = Arc::new(gate);
        self.handle.install_serve(Arc::clone(&gate)).await;
        tracing::info!("fabric-libp2p: NAR serve session started");
        let guard = ServeTeardown {
            gate,
            handle: self.handle.clone(),
        };
        Ok(ServeHandle::with_teardown("libp2p-nar", Box::new(guard)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nar::{MemoryNarSupplier, ServeCountAcquire};
    use crate::swarm::{Node, NodeConfig};
    use peer_fabric::ServeBudget;

    /// MED#4 BITE (the SHARED server-owned in-flight-serve counter is wired into EVERY serve session):
    /// the profile `concurrent_serves_count` ceiling must hold across a teardown->re-serve HANDOFF, so
    /// two PRODUCTION `Libp2pServer::serve()` sessions reserve against the SAME counter (combined bound
    /// `N`, never `2N`). The nar.rs handoff test constructs two gates over its OWN shared `Arc`, so it
    /// never exercises `serve()`'s `Arc::clone(&self.serve_inflight_counter)` — replacing that clone with
    /// a fresh per-session counter stayed green there. This drives `serve()` TWICE through the real
    /// server and observes (via the read-only `peek_installed_serve_gate`) that the two installed gates
    /// share the count.
    ///
    /// MUTATION-PROVEN: replace `Arc::clone(&self.serve_inflight_counter)` in [`Libp2pServer::serve`]
    /// with `Arc::new(AtomicU64::new(0))` (a per-session counter) — the successor gate then acquires its
    /// own full `N` while the predecessor still holds `N` (the handoff reaches `2N`), so the `Full`
    /// assertion below reddens. Restore -> GREEN.
    #[tokio::test]
    async fn serve_sessions_share_the_server_owned_serve_counter() {
        const N: u64 = 3;
        let node =
            Node::start(NodeConfig::new([151u8; 32]).with_network_scope("med4-shared-counter"))
                .expect("the node starts");
        let supplier = Arc::new(MemoryNarSupplier::new([b"unused".to_vec()]));
        let server = Libp2pServer::new(
            node.handle.clone(),
            supplier,
            TaskSupervisorHandle::disconnected(),
        );
        server.set_serve_concurrency(N);

        // Session 1: install its gate, then FILL its `N` count permits (held, not dropped).
        let _session1 = server
            .serve(ServeBudget::default())
            .await
            .expect("serve session 1 installs");
        let gate1 = node
            .handle
            .peek_installed_serve_gate()
            .expect("session 1 gate installed");
        let mut held = Vec::new();
        for i in 0..N {
            match gate1.try_acquire_serve_count() {
                ServeCountAcquire::Admitted(permit) => held.push(permit),
                ServeCountAcquire::Full => panic!("session 1 serve {i} within its N must admit"),
                ServeCountAcquire::Unbounded => panic!("a wired server gate must not be Unbounded"),
            }
        }

        // Session 2 (the re-serve handoff): its gate must see the SHARED counter already at `N`, so its
        // VERY FIRST acquire is `Full` — the combined in-flight total is bounded to `N`, never `2N`.
        let _session2 = server
            .serve(ServeBudget::default())
            .await
            .expect("serve session 2 installs");
        let gate2 = node
            .handle
            .peek_installed_serve_gate()
            .expect("session 2 gate installed");
        match gate2.try_acquire_serve_count() {
            ServeCountAcquire::Full => {}
            ServeCountAcquire::Admitted(_) => panic!(
                "handoff bypass: session 2 acquired a permit while session 1 holds the full N — the \
                 serve counter is NOT shared across sessions (mutation: per-session counter)"
            ),
            ServeCountAcquire::Unbounded => panic!("a wired server gate must not be Unbounded"),
        }
    }
}
