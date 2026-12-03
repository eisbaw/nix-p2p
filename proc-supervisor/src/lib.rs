//! `proc-supervisor` - stack-neutral supervision of daemon-owned work.
//!
//! Two coupled primitives, not specific to any p2p stack, so the stack-neutral
//! `daemon-core` frontend and a backend (`fabric-libp2p`) can BOTH build on them
//! without a crate cycle (docs/peer-fabric-seam.md "Crate topology"):
//!
//!   * [`process_group`] - a non-abortable OS subprocess job on its own process
//!     group, owned by a dedicated waiter thread; the daemon's NAR producers and
//!     the iroh supervised-supplier both run their `nix`/helper subprocesses here.
//!   * [`task_supervisor`] - [`TaskSupervisor`], bounded ownership of async tasks
//!     (the daemon's HTTP accept loop, provider request handlers, node-lookup
//!     work) that must not outlive their runtime owner, plus a killable-subprocess
//!     bridge (`execute_process`) over `process_group`.
//!
//! This crate carries ZERO p2p dependencies (tokio + rustix only), so both the
//! frontend and either backend can link it.

pub mod process_group;
pub mod task_supervisor;

pub use process_group::PreSpawnGate;

pub use task_supervisor::{
    MAX_OWNED_TASKS, ProcessCleanupTicket, SupervisedProcessCompletion, SupervisedProcessOutput,
    SupervisedProcessStream, SupervisorError, TaskSupervisor, TaskSupervisorHandle, TrackedTask,
};
