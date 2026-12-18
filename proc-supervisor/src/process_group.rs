//! Non-abortable subprocess jobs used by every NAR producer.
//!
//! The control record is registered before a dedicated OS thread is launched.
//! That thread performs the spawn, owns [`std::process::Child`], drains both pipes,
//! and is the ONLY direct-child waiter. Async futures merely poll its completion;
//! aborting or dropping them requests cancellation but cannot detach the worker.
//!
//! The daemon is a child subreaper, so after the direct child exits the worker
//! kills its fresh process group and reaps adopted descendants to `ECHILD`.
//! Linux can keep a task forever in uninterruptible (`D`) state on broken kernel
//! IO. No userspace deadline can reap that task. Shutdown may therefore report a
//! still-owned job, but the worker and registry retain ownership and keep waiting
//! until the kernel makes it reapable.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt;
use std::io::Read;
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use rustix::process::{Pid, Signal, WaitOptions};
use tokio::sync::mpsc;

static JOB_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessJobError {
    message: String,
    report_to_registry: bool,
}

impl ProcessJobError {
    fn operational(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            report_to_registry: true,
        }
    }

    fn cancelled(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            report_to_registry: false,
        }
    }

    /// A [`PreSpawnGate`] refused this spawn (e.g. an over-cap amplification decline). Like a
    /// cancel, this is NOT a node-side operational fault, so it is NOT recorded in the registry's
    /// failure latch: a peer-induced decline flood must not manufacture a node failure report.
    fn declined(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            report_to_registry: false,
        }
    }
}

/// A gate consulted synchronously in [`run_worker_inner`] under the launch mutex, AFTER the
/// cancel check and IMMEDIATELY BEFORE `Command::spawn`. Returning `true` proceeds to the spawn;
/// returning `false` ABORTS it with a declined [`ProcessJobError`] and no child is created.
///
/// This is the seam TASK-297 uses to make a per-peer amplification CHARGE atomic with the actual
/// OS spawn (HIGH-A): the gate runs in the SAME critical section that serialises cancel-vs-spawn,
/// so a cancel-before-spawn returns before the gate is ever consulted (nothing is charged), and an
/// over-cap decline provably prevents the spawn. A gate that charges MUST be observed as spawned;
/// there is no refund path once it returns `true`.
pub type PreSpawnGate = Box<dyn FnOnce() -> bool + Send>;

impl fmt::Display for ProcessJobError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ProcessJobError {}

#[derive(Debug)]
pub struct ProcessJobSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub environment: Vec<(OsString, OsString)>,
    /// Retain at most this limit plus one proof byte. `None` is the synchronous
    /// availability hash path, whose existing contract buffers the whole NAR.
    pub stdout_limit: Option<usize>,
    pub stderr_limit: usize,
}

#[derive(Debug)]
pub struct ProcessJobOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_exceeded_limit: bool,
    /// Number of stdout bytes observed, saturated at `stdout_limit + 1` when a
    /// limit is configured. This remains meaningful for streaming jobs, whose
    /// stdout is deliberately not retained in [`Self::stdout`].
    pub stdout_bytes_read: usize,
}

enum StdoutMode {
    Retain,
    /// Send at most one 64-KiB chunk at a time. The worker uses `try_send` and
    /// retains one pending chunk while continuing to drain stderr and poll
    /// cancellation/child exit, so a slow consumer cannot deadlock the sole
    /// process-group supervision loop.
    Stream(mpsc::Sender<Vec<u8>>),
}

/// Enable process-global child adoption before any worker is allowed to spawn.
pub(crate) fn ensure_child_subreaper() -> Result<(), ProcessJobError> {
    static INITIALIZED: OnceLock<Result<(), String>> = OnceLock::new();
    INITIALIZED
        .get_or_init(|| {
            rustix::process::set_child_subreaper(Some(rustix::process::getpid())).map_err(|error| {
                format!("enabling child subreaper for supervised producers: {error}")
            })
        })
        .clone()
        .map_err(ProcessJobError::operational)
}

#[derive(Default)]
struct LaunchState {
    cancelled: bool,
}

struct CompletionState {
    result: Option<Result<ProcessJobOutput, ProcessJobError>>,
}

struct ProcessJobControl {
    id: u64,
    label: String,
    launch: Mutex<LaunchState>,
    completion: Mutex<CompletionState>,
    completion_changed: Condvar,
    #[cfg(test)]
    stream_backpressured: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    slept_with_ready_output: std::sync::atomic::AtomicBool,
}

impl ProcessJobControl {
    fn cancel(&self) {
        // REQUEST, never signal. Only the OWNING worker thread signals the process
        // group, via the `OwnedProcessGroup` it owns - its PGID never crosses to
        // another thread. Signalling a PGID copied out here raced the worker's reap:
        // the worker could reap the group and the OS could reuse the ID for an
        // unrelated process group before this kill ran. The worker's supervision
        // loop polls this flag at most every ~1 ms and performs the kill itself, so a
        // cancelled job is killed promptly by its owner - and a ticket dropped after
        // the worker retired the group can signal nothing at all.
        match self.launch.lock() {
            Ok(mut launch) => launch.cancelled = true,
            Err(poisoned) => poisoned.into_inner().cancelled = true,
        }
        self.completion_changed.notify_all();
    }

    fn is_cancelled(&self) -> bool {
        match self.launch.lock() {
            Ok(launch) => launch.cancelled,
            Err(poisoned) => poisoned.into_inner().cancelled,
        }
    }

    fn try_take_result(&self) -> Option<Result<ProcessJobOutput, ProcessJobError>> {
        match self.completion.lock() {
            Ok(mut completion) => completion.result.take(),
            Err(poisoned) => poisoned.into_inner().result.take(),
        }
    }
}

#[derive(Default)]
struct ProcessJobRegistryInner {
    jobs: Mutex<HashMap<u64, Arc<ProcessJobControl>>>,
    failures: Mutex<FailureLatch>,
}

/// Runtime-owned set of workers that have not yet proved child-free completion.
#[derive(Clone, Default)]
pub struct ProcessJobRegistry {
    inner: Arc<ProcessJobRegistryInner>,
}

impl ProcessJobRegistry {
    pub fn start(
        &self,
        label: impl Into<String>,
        spec: ProcessJobSpec,
    ) -> Result<ProcessJob, ProcessJobError> {
        let result = ProcessJob::start(
            label.into(),
            spec,
            StdoutMode::Retain,
            None,
            Some(Arc::clone(&self.inner)),
        );
        if let Err(error) = &result
            && error.report_to_registry
        {
            match self.inner.failures.lock() {
                Ok(mut failures) => failures.record(error.to_string()),
                Err(poisoned) => poisoned.into_inner().record(error.to_string()),
            }
        }
        result
    }

    /// Start a job whose stdout is delivered through a bounded channel instead
    /// of retained in memory. Closing `stdout` cancels and reaps the process
    /// group. The receiver capacity is chosen by the caller; the worker itself
    /// never accumulates more than one additional pending 64-KiB chunk.
    pub fn start_streaming(
        &self,
        label: impl Into<String>,
        spec: ProcessJobSpec,
        stdout: mpsc::Sender<Vec<u8>>,
        pre_spawn: Option<PreSpawnGate>,
    ) -> Result<ProcessJob, ProcessJobError> {
        let result = ProcessJob::start(
            label.into(),
            spec,
            StdoutMode::Stream(stdout),
            pre_spawn,
            Some(Arc::clone(&self.inner)),
        );
        if let Err(error) = &result
            && error.report_to_registry
        {
            match self.inner.failures.lock() {
                Ok(mut failures) => failures.record(error.to_string()),
                Err(poisoned) => poisoned.into_inner().record(error.to_string()),
            }
        }
        result
    }

    /// O(1) per live job: request kill without waiting. The workers remain the
    /// sole waiters and remove themselves only after actual cleanup.
    pub fn cancel_all(&self) {
        let jobs = match self.inner.jobs.lock() {
            Ok(jobs) => jobs.values().cloned().collect::<Vec<_>>(),
            Err(poisoned) => poisoned.into_inner().values().cloned().collect(),
        };
        for job in jobs {
            job.cancel();
        }
    }

    pub fn active_len(&self) -> usize {
        match self.inner.jobs.lock() {
            Ok(jobs) => jobs.len(),
            Err(poisoned) => poisoned.into_inner().len(),
        }
    }

    pub fn active_labels(&self) -> Vec<String> {
        match self.inner.jobs.lock() {
            Ok(jobs) => jobs.values().map(|job| job.label.clone()).collect(),
            Err(poisoned) => poisoned
                .into_inner()
                .values()
                .map(|job| job.label.clone())
                .collect(),
        }
    }

    pub fn recorded_failures(&self) -> Vec<String> {
        let failures = match self.inner.failures.lock() {
            Ok(failures) => failures,
            Err(poisoned) => poisoned.into_inner(),
        };
        failures
            .summary("process-job registry")
            .into_iter()
            .collect()
    }
}

/// A control/observation ticket for one non-abortable worker.
pub struct ProcessJob {
    control: Arc<ProcessJobControl>,
}

impl ProcessJob {
    pub fn standalone(
        label: impl Into<String>,
        spec: ProcessJobSpec,
    ) -> Result<Self, ProcessJobError> {
        Self::start(label.into(), spec, StdoutMode::Retain, None, None)
    }

    fn start(
        label: String,
        spec: ProcessJobSpec,
        stdout_mode: StdoutMode,
        pre_spawn: Option<PreSpawnGate>,
        registry: Option<Arc<ProcessJobRegistryInner>>,
    ) -> Result<Self, ProcessJobError> {
        ensure_child_subreaper()?;
        let id = JOB_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let control = Arc::new(ProcessJobControl {
            id,
            label,
            launch: Mutex::new(LaunchState::default()),
            completion: Mutex::new(CompletionState { result: None }),
            completion_changed: Condvar::new(),
            #[cfg(test)]
            stream_backpressured: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            slept_with_ready_output: std::sync::atomic::AtomicBool::new(false),
        });
        if let Some(registry) = registry.as_ref() {
            registry
                .jobs
                .lock()
                .map_err(|_| ProcessJobError::operational("process-job registry mutex poisoned"))?
                .insert(id, Arc::clone(&control));
        }
        let worker_control = Arc::clone(&control);
        let worker_registry = registry.clone();
        if let Err(error) = std::thread::Builder::new()
            .name(format!("nix-p2p-process-{id}"))
            .spawn(move || {
                run_worker(
                    worker_control,
                    spec,
                    stdout_mode,
                    pre_spawn,
                    worker_registry,
                )
            })
        {
            if let Some(registry) = registry.as_ref()
                && let Ok(mut jobs) = registry.jobs.lock()
            {
                jobs.remove(&id);
            }
            return Err(ProcessJobError::operational(format!(
                "starting non-abortable process worker: {error}"
            )));
        }
        Ok(Self { control })
    }

    pub fn cancel(&self) {
        self.control.cancel();
    }

    pub fn try_take_result(&self) -> Option<Result<ProcessJobOutput, ProcessJobError>> {
        self.control.try_take_result()
    }

    pub fn wait(self) -> Result<ProcessJobOutput, ProcessJobError> {
        loop {
            if let Some(result) = self.try_take_result() {
                return result;
            }
            let completion = self.control.completion.lock().map_err(|_| {
                ProcessJobError::operational("process-job completion mutex poisoned")
            })?;
            drop(
                self.control
                    .completion_changed
                    .wait_while(completion, |state| state.result.is_none())
                    .map_err(|_| {
                        ProcessJobError::operational(
                            "process-job completion mutex poisoned while waiting",
                        )
                    })?,
            );
        }
    }
}

impl Drop for ProcessJob {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

#[derive(Default)]
struct FailureLatch {
    first: Option<String>,
    count: usize,
}

impl FailureLatch {
    fn record(&mut self, message: impl Into<String>) {
        self.count = self.count.saturating_add(1);
        if self.first.is_none() {
            self.first = Some(message.into());
        }
    }

    fn finish(self, label: &str) -> Option<ProcessJobError> {
        self.first.map(|first| {
            ProcessJobError::operational(format!(
                "{label}: {first} ({} process-worker error(s) total)",
                self.count
            ))
        })
    }

    fn summary(&self, label: &str) -> Option<String> {
        self.first.as_ref().map(|first| {
            format!(
                "{label}: {first} ({} process-worker error(s) total)",
                self.count
            )
        })
    }
}

/// Sole ownership of one spawned process and every descendant that remains in
/// its fresh process group.
///
/// `std::process::Child::drop` neither kills nor waits. Keeping this record
/// outside the post-spawn unwind boundary is therefore load-bearing: a panic in
/// pipe draining or supervision is caught while the live child is still
/// available for an explicit group kill and reap. `Drop` is the last-resort
/// fail-closed path if cleanup itself unwinds; it does not return while a direct
/// child or adopted same-PGID descendant remains waitable.
struct OwnedProcessGroup {
    child: Child,
    pgid: Pid,
    kill_sent: bool,
    direct_status: Option<ExitStatus>,
    descendants_reaped: bool,
}

impl OwnedProcessGroup {
    fn new(child: Child) -> Self {
        let pgid = Pid::from_child(&child);
        Self {
            child,
            pgid,
            kill_sent: false,
            direct_status: None,
            descendants_reaped: false,
        }
    }

    fn is_child_free(&self) -> bool {
        self.direct_status.is_some() && self.descendants_reaped
    }

    /// The leader pins the PGID even as a zombie. Observe its exit without
    /// consuming the status, signal the group while the leader still pins it,
    /// then reap. Cancellation and overflow may start this sequence earlier.
    /// A buffered stdout tail can outlive the entire group, so even a forced
    /// poll must never signal after the leader has been reaped.
    fn poll_retirement(&mut self, force: bool) -> Result<(), ProcessJobError> {
        use rustix::process::{WaitId, WaitIdOptions, waitid};

        if self.direct_status.is_none() {
            if !self.kill_sent {
                let flags = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
                let exited = loop {
                    match waitid(WaitId::Pid(self.pgid), flags) {
                        Ok(status) => break status.is_some(),
                        Err(rustix::io::Errno::INTR) => continue,
                        Err(error) => {
                            return Err(ProcessJobError::operational(format!(
                                "observing supervised group leader: {error}"
                            )));
                        }
                    }
                };
                if !exited && !force {
                    return Ok(());
                }
                kill_group(self.pgid)?;
                self.kill_sent = true;
            }
            self.direct_status = self.child.try_wait().map_err(|error| {
                ProcessJobError::operational(format!("waiting direct child: {error}"))
            })?;
        }
        if self.direct_status.is_some() && !self.descendants_reaped {
            self.descendants_reaped = reap_descendants_once(self.pgid)?;
        }
        Ok(())
    }

    /// Errors are latched and returned only after child-free completion. A
    /// persistent kernel failure (including an unkillable D-state task) keeps
    /// this sole owner blocked here instead of falsely publishing completion.
    fn kill_and_reap(&mut self, label: &str) -> Result<(), ProcessJobError> {
        let mut failures = FailureLatch::default();
        while !self.is_child_free() {
            if let Err(error) = self.poll_retirement(true) {
                failures.record(error.to_string());
            }
            if !self.is_child_free() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        match failures.finish(label) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl Drop for OwnedProcessGroup {
    fn drop(&mut self) {
        if self.is_child_free() {
            return;
        }
        if let Err(error) = self.kill_and_reap("process-group unwind fallback") {
            eprintln!("daemon: {error}");
        }
    }
}

fn panic_detail(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|message| (*message).to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "non-string panic payload".into())
}

#[cfg(test)]
struct PostSpawnPanicFailpoint {
    label: String,
    ready_file: PathBuf,
}

#[cfg(test)]
static POST_SPAWN_PANIC_FAILPOINT: Mutex<Option<PostSpawnPanicFailpoint>> = Mutex::new(None);

#[cfg(test)]
fn arm_post_spawn_panic(label: String, ready_file: PathBuf) {
    let mut failpoint = match POST_SPAWN_PANIC_FAILPOINT.lock() {
        Ok(failpoint) => failpoint,
        Err(poisoned) => poisoned.into_inner(),
    };
    assert!(
        failpoint.is_none(),
        "post-spawn panic failpoint already armed"
    );
    *failpoint = Some(PostSpawnPanicFailpoint { label, ready_file });
}

/// A one-shot barrier a test arms for a specific job label. The worker parks at
/// [`maybe_block_before_launch`] (BEFORE the launch mutex), signals `reached`, then blocks on
/// `proceed` until the test releases it - a deterministic window in which the test can cancel the
/// job so the launch-mutex cancel check provably fires before the pre-spawn gate.
#[cfg(test)]
struct PreLaunchBarrier {
    label: String,
    reached: std::sync::mpsc::SyncSender<()>,
    proceed: std::sync::mpsc::Receiver<()>,
}

#[cfg(test)]
static PRE_LAUNCH_BARRIER: Mutex<Vec<PreLaunchBarrier>> = Mutex::new(Vec::new());

/// Arm the pre-launch barrier for `label`. Returns `(reached_rx, proceed_tx)`: the worker sends on
/// `reached` when it parks at the barrier; the test then does its work (e.g. cancels) and sends on
/// `proceed` to release the worker.
#[cfg(test)]
fn arm_pre_launch_barrier(
    label: impl Into<String>,
) -> (
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::SyncSender<()>,
) {
    let label = label.into();
    let (reached_tx, reached_rx) = std::sync::mpsc::sync_channel(1);
    let (proceed_tx, proceed_rx) = std::sync::mpsc::sync_channel(1);
    let mut barriers = match PRE_LAUNCH_BARRIER.lock() {
        Ok(barriers) => barriers,
        Err(poisoned) => poisoned.into_inner(),
    };
    assert!(
        !barriers.iter().any(|armed| armed.label == label),
        "pre-launch barrier already armed for label {label}"
    );
    barriers.push(PreLaunchBarrier {
        label,
        reached: reached_tx,
        proceed: proceed_rx,
    });
    (reached_rx, proceed_tx)
}

#[cfg(test)]
fn maybe_block_before_launch(label: &str) {
    let barrier = {
        let mut barriers = match PRE_LAUNCH_BARRIER.lock() {
            Ok(barriers) => barriers,
            Err(poisoned) => poisoned.into_inner(),
        };
        barriers
            .iter()
            .position(|armed| armed.label == label)
            .map(|idx| barriers.remove(idx))
    };
    if let Some(armed) = barrier {
        // Announce arrival at the pre-launch point, then block until the test releases us.
        let _ = armed.reached.send(());
        let _ = armed.proceed.recv();
    }
}

#[cfg(test)]
fn maybe_panic_after_spawn(label: &str) {
    let ready_file = {
        let mut failpoint = match POST_SPAWN_PANIC_FAILPOINT.lock() {
            Ok(failpoint) => failpoint,
            Err(poisoned) => poisoned.into_inner(),
        };
        match failpoint.as_ref() {
            Some(armed) if armed.label == label => failpoint.take().map(|armed| armed.ready_file),
            _ => None,
        }
    };
    let Some(ready_file) = ready_file else {
        return;
    };

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if std::fs::read_to_string(&ready_file).is_ok_and(|raw| raw.split_whitespace().count() == 2)
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "post-spawn panic helper did not publish child and grandchild PIDs"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("deterministic panic after process-group publication");
}

/// A one-shot barrier a test arms for a specific job label; the worker parks at
/// [`maybe_park_after_spawn`] - the instant it has taken SOLE ownership of the fresh
/// process group but is not yet running its supervision loop (the only legal
/// signaller). This gives a test a deterministic window in which a cancel is
/// requested while the owner provably cannot act on it yet.
#[cfg(test)]
struct PostSpawnPark {
    label: String,
    reached: std::sync::mpsc::SyncSender<()>,
    proceed: std::sync::mpsc::Receiver<()>,
}

#[cfg(test)]
static POST_SPAWN_PARK: Mutex<Option<PostSpawnPark>> = Mutex::new(None);

/// Arm the post-spawn park for `label`. Returns `(reached_rx, proceed_tx)`: the worker
/// sends on `reached` when it parks; the test then does its work (e.g. cancels) and
/// sends on `proceed` to release the worker.
#[cfg(test)]
fn arm_post_spawn_park(
    label: impl Into<String>,
) -> (
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::SyncSender<()>,
) {
    let (reached_tx, reached_rx) = std::sync::mpsc::sync_channel(1);
    let (proceed_tx, proceed_rx) = std::sync::mpsc::sync_channel(1);
    let mut park = match POST_SPAWN_PARK.lock() {
        Ok(park) => park,
        Err(poisoned) => poisoned.into_inner(),
    };
    assert!(park.is_none(), "post-spawn park already armed");
    *park = Some(PostSpawnPark {
        label: label.into(),
        reached: reached_tx,
        proceed: proceed_rx,
    });
    (reached_rx, proceed_tx)
}

#[cfg(test)]
fn maybe_park_after_spawn(label: &str) {
    let parked = {
        let mut park = match POST_SPAWN_PARK.lock() {
            Ok(park) => park,
            Err(poisoned) => poisoned.into_inner(),
        };
        match park.as_ref() {
            Some(armed) if armed.label == label => park.take(),
            _ => None,
        }
    };
    if let Some(armed) = parked {
        // Announce sole ownership of the fresh group, then block until released.
        let _ = armed.reached.send(());
        let _ = armed.proceed.recv();
    }
}

fn run_worker(
    control: Arc<ProcessJobControl>,
    spec: ProcessJobSpec,
    stdout_mode: StdoutMode,
    pre_spawn: Option<PreSpawnGate>,
    registry: Option<Arc<ProcessJobRegistryInner>>,
) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_worker_inner(&control, spec, stdout_mode, pre_spawn)
    }))
    .unwrap_or_else(|panic| {
        let detail = panic_detail(panic.as_ref());
        Err(ProcessJobError::operational(format!(
            "{} worker panicked: {detail}",
            control.label
        )))
    });
    // The PGID was never published to another thread (the worker is the sole
    // signaller), so there is nothing to retire here: nothing a dropped result
    // ticket could signal, not even a reused process-group ID.
    if let Some(registry) = registry.as_ref()
        && let Err(error) = &result
        && error.report_to_registry
    {
        match registry.failures.lock() {
            Ok(mut failures) => failures.record(error.to_string()),
            Err(poisoned) => poisoned.into_inner().record(error.to_string()),
        }
    }
    // Retire the child-free worker before publishing its result. Both blocking
    // and polling waiters may inspect the registry immediately on completion.
    if let Some(registry) = registry {
        match registry.jobs.lock() {
            Ok(mut jobs) => {
                jobs.remove(&control.id);
            }
            Err(poisoned) => {
                poisoned.into_inner().remove(&control.id);
            }
        }
    }
    *match control.completion.lock() {
        Ok(completion) => completion,
        Err(poisoned) => poisoned.into_inner(),
    } = CompletionState {
        result: Some(result),
    };
    control.completion_changed.notify_all();
}

fn run_worker_inner(
    control: &Arc<ProcessJobControl>,
    spec: ProcessJobSpec,
    stdout_mode: StdoutMode,
    pre_spawn: Option<PreSpawnGate>,
) -> Result<ProcessJobOutput, ProcessJobError> {
    let mut command = std::process::Command::new(&spec.program);
    command
        .args(&spec.args)
        .envs(spec.environment.iter().map(|(key, value)| (key, value)))
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Test-only deterministic barrier BEFORE the launch mutex: lets a test park the worker here,
    // arrange a cancel, then release it so the cancel is provably observed at the launch check below
    // (proving a cancel-before-spawn never consults the pre-spawn gate). No-op in production.
    #[cfg(test)]
    maybe_block_before_launch(&control.label);

    // Serializes cancel-vs-spawn. A cancel before this lock prevents spawn; a cancel
    // after it is turned into a group SIGKILL by the OWNER's supervision loop (the
    // worker is the only thread that signals a process group - see [`ProcessJobControl::cancel`]).
    let mut owned = {
        let launch = control
            .launch
            .lock()
            .map_err(|_| ProcessJobError::operational("process-job launch mutex poisoned"))?;
        let stdout_closed =
            matches!(&stdout_mode, StdoutMode::Stream(sender) if sender.is_closed());
        if launch.cancelled || stdout_closed {
            return Err(ProcessJobError::cancelled(format!(
                "{} cancelled before subprocess spawn",
                control.label
            )));
        }
        // Consult the pre-spawn gate atomically with the spawn, inside the same
        // launch-mutex critical section that serialises cancel-vs-spawn. It runs
        // strictly after the cancel/closed-stream check (so a cancel or abandoned
        // consumer observed before this point returns without consulting the gate)
        // and strictly before `Command::spawn` (so an over-cap decline prevents
        // the spawn). Once past this point a later cancel kills an already-charged
        // process with no refund.
        //
        // Caveat: the gate runs just before the fallible `command.spawn()` below,
        // so a node-side exec failure can still be charged with no process created.
        if let Some(gate) = pre_spawn
            && !gate()
        {
            return Err(ProcessJobError::declined(format!(
                "{} declined before subprocess spawn (amplification cap)",
                control.label
            )));
        }
        let child = command.spawn().map_err(|error| {
            ProcessJobError::operational(format!(
                "spawning {} for {}: {error}",
                spec.program.display(),
                control.label
            ))
        })?;
        // Construct the owner the instant the child exists. `from_child` is
        // infallible for an OS-spawned child, leaving no post-spawn error path
        // on which bare `Child::drop` could detach it, and keeping the group's
        // PGID worker-private for the whole lifecycle.
        OwnedProcessGroup::new(child)
    };

    // The live Child + PGID owner intentionally lives OUTSIDE this closure.
    // Any panic after spawn returns here while the sole waiter is still
    // available for explicit cleanup; only then may run_worker publish
    // completion or remove the registry entry.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        #[cfg(test)]
        maybe_panic_after_spawn(&control.label);
        supervise_owned_process_group(control, spec, stdout_mode, &mut owned)
    })) {
        Ok(result) => result,
        Err(panic) => {
            let detail = panic_detail(panic.as_ref());
            let cleanup = owned.kill_and_reap(&control.label).err();
            let cleanup_detail = cleanup
                .map(|error| format!("; cleanup completed with errors: {error}"))
                .unwrap_or_default();
            Err(ProcessJobError::operational(format!(
                "{} worker panicked: {detail}{cleanup_detail}",
                control.label
            )))
        }
    }
}

fn supervise_owned_process_group(
    control: &Arc<ProcessJobControl>,
    spec: ProcessJobSpec,
    stdout_mode: StdoutMode,
    owned: &mut OwnedProcessGroup,
) -> Result<ProcessJobOutput, ProcessJobError> {
    #[cfg(test)]
    maybe_park_after_spawn(&control.label);
    let mut failures = FailureLatch::default();
    let mut stdout = owned.child.stdout.take();
    let mut stderr = owned.child.stderr.take();
    if stdout.is_none() {
        failures.record("subprocess stdout pipe was not created");
        control.cancel();
    }
    if stderr.is_none() {
        failures.record("subprocess stderr pipe was not created");
        control.cancel();
    }
    if let Some(pipe) = stdout.as_ref()
        && let Err(error) = make_nonblocking(pipe)
    {
        failures.record(format!("making subprocess stdout nonblocking: {error}"));
        stdout = None;
        control.cancel();
    }
    if let Some(pipe) = stderr.as_ref()
        && let Err(error) = make_nonblocking(pipe)
    {
        failures.record(format!("making subprocess stderr nonblocking: {error}"));
        stderr = None;
        control.cancel();
    }

    let mut stdout_bytes = Vec::new();
    let mut stdout_bytes_read = 0usize;
    let mut stderr_bytes = Vec::new();
    let mut stdout_exceeded_limit = false;
    let mut pending_stdout = None;
    let stdout_sender = match stdout_mode {
        StdoutMode::Retain => None,
        StdoutMode::Stream(sender) => Some(sender),
    };
    // Reused across every WouldBlock poll. A fresh allocation is needed only
    // when an actual chunk transfers ownership into the bounded channel.
    let mut stdout_scratch = stdout_sender.as_ref().map(|_| vec![0u8; 64 * 1024]);

    loop {
        // Cancellation must not depend on a streaming consumer making room.
        // Discard the one bounded pending chunk and close our stdout pipe before
        // trying the channel again; otherwise a cleanup-ticket/supervisor cancel
        // can leave the worker retrying `Full` forever after the child is dead.
        // A streaming stdout overrun is NOT a cancel: it kills the group where it
        // is detected but keeps the allowed prefix of the crossing read pending,
        // delivered like any chunk before EOF. Retain mode has no pending chunk
        // and still cancels on overrun.
        if control.is_cancelled() {
            pending_stdout = None;
            stdout = None;
        }
        let mut retry_immediately = false;
        if let Some(sender) = stdout_sender.as_ref() {
            if let Some(chunk) = pending_stdout.take() {
                match sender.try_send(chunk) {
                    Ok(()) => {}
                    Err(mpsc::error::TrySendError::Full(chunk)) => {
                        #[cfg(test)]
                        control.stream_backpressured.store(true, Ordering::Release);
                        pending_stdout = Some(chunk);
                    }
                    Err(mpsc::error::TrySendError::Closed(_chunk)) => {
                        stdout = None;
                        control.cancel();
                    }
                }
            }
            // Read only when the previous chunk has been accepted. This is the
            // process-pipe backpressure point; stderr/cancel/wait handling below
            // continues even while `pending_stdout` occupies the one slot.
            if pending_stdout.is_none()
                && let Some(pipe) = stdout.as_mut()
            {
                let scratch = stdout_scratch
                    .as_mut()
                    .expect("streaming stdout always has one reusable scratch buffer");
                match pipe.read(scratch) {
                    Ok(0) => stdout = None,
                    Ok(read) => {
                        let previous = stdout_bytes_read;
                        stdout_bytes_read = match spec.stdout_limit {
                            Some(limit) => {
                                previous.saturating_add(read).min(limit.saturating_add(1))
                            }
                            None => previous.saturating_add(read),
                        };
                        let allowed = spec
                            .stdout_limit
                            .map(|limit| limit.saturating_sub(previous))
                            .unwrap_or(read)
                            .min(read);
                        if allowed != 0 {
                            let mut chunk = std::mem::replace(scratch, vec![0u8; 64 * 1024]);
                            chunk.truncate(allowed);
                            pending_stdout = Some(chunk);
                            retry_immediately = true;
                        }
                        if allowed != read {
                            stdout_exceeded_limit = true;
                            stdout = None;
                            // Kill now, before the stderr drain below can keep this
                            // iteration busy; not via `control.cancel()`, which would
                            // drop the allowed prefix pending above.
                            if let Err(error) = owned.poll_retirement(true) {
                                failures.record(error.to_string());
                            }
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) => {
                        failures.record(format!("reading subprocess stdout: {error}"));
                        stdout = None;
                        control.cancel();
                    }
                }
            }
        } else if let Some(pipe) = stdout.as_mut() {
            match drain_pipe(pipe, &mut stdout_bytes, spec.stdout_limit, true) {
                Ok(DrainState::Open) => {}
                Ok(DrainState::BatchFull) => retry_immediately = true,
                Ok(DrainState::Eof) => stdout = None,
                Ok(DrainState::Exceeded) => {
                    stdout_exceeded_limit = true;
                    stdout = None;
                    control.cancel();
                }
                Err(error) => {
                    failures.record(format!("reading subprocess stdout: {error}"));
                    stdout = None;
                    control.cancel();
                }
            }
            stdout_bytes_read = stdout_bytes.len();
        }
        if let Some(pipe) = stderr.as_mut() {
            match drain_pipe(pipe, &mut stderr_bytes, Some(spec.stderr_limit), false) {
                Ok(DrainState::Open | DrainState::Exceeded) => {}
                Ok(DrainState::BatchFull) => retry_immediately = true,
                Ok(DrainState::Eof) => stderr = None,
                Err(error) => {
                    failures.record(format!("reading subprocess stderr: {error}"));
                    stderr = None;
                    control.cancel();
                }
            }
        }

        // A failed signal is retried before reaping. Once retired, the
        // worker only drains the remaining pipe data and pending chunk.
        if let Err(error) = owned.poll_retirement(control.is_cancelled() || stdout_exceeded_limit) {
            failures.record(error.to_string());
            control.cancel();
        }
        if owned.is_child_free() && stdout.is_none() && pending_stdout.is_none() && stderr.is_none()
        {
            break;
        }
        // Send a new chunk or resume a busy pipe without an extra sleep.
        // A full channel alone still backs off.
        if retry_immediately {
            continue;
        }
        #[cfg(test)]
        if pending_stdout.is_some() && stdout_sender.as_ref().is_some_and(|s| s.capacity() > 0) {
            control
                .slept_with_ready_output
                .store(true, Ordering::Release);
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    if let Some(error) = failures.finish(&control.label) {
        return Err(error);
    }
    Ok(ProcessJobOutput {
        status: owned.direct_status.ok_or_else(|| {
            ProcessJobError::operational(format!(
                "{} reached child-free completion without direct status",
                control.label
            ))
        })?,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
        stdout_exceeded_limit,
        stdout_bytes_read,
    })
}

enum DrainState {
    Open,
    BatchFull,
    Eof,
    Exceeded,
}

fn make_nonblocking(pipe: impl AsFd) -> Result<(), rustix::io::Errno> {
    let flags = rustix::fs::fcntl_getfl(pipe.as_fd())?;
    rustix::fs::fcntl_setfl(pipe.as_fd(), flags | rustix::fs::OFlags::NONBLOCK)
}

fn drain_pipe(
    pipe: &mut (impl Read + ?Sized),
    retained: &mut Vec<u8>,
    limit: Option<usize>,
    stop_on_exceeded: bool,
) -> std::io::Result<DrainState> {
    let mut chunk = [0u8; 64 * 1024];
    // A nonblocking pipe can stay readable even after the retention limit.
    // Count attempts (including EINTR) so the worker always gets back to
    // cancellation, the other pipe and process-group retirement.
    const READS_PER_TURN: usize = 64;
    for _ in 0..READS_PER_TURN {
        match pipe.read(&mut chunk) {
            Ok(0) => return Ok(DrainState::Eof),
            Ok(read) => {
                let retain_limit = limit
                    .and_then(|limit| limit.checked_add(usize::from(stop_on_exceeded)))
                    .unwrap_or(usize::MAX);
                let keep = read.min(retain_limit.saturating_sub(retained.len()));
                retained.extend_from_slice(&chunk[..keep]);
                if let Some(limit) = limit
                    && (retained.len() > limit || keep != read)
                    && stop_on_exceeded
                {
                    return Ok(DrainState::Exceeded);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                return Ok(DrainState::Open);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(DrainState::BatchFull)
}

fn kill_group(pgid: Pid) -> Result<(), ProcessJobError> {
    #[cfg(test)]
    if tests::intercept_group_signal(pgid) {
        return Ok(());
    }
    match rustix::process::kill_process_group(pgid, Signal::KILL) {
        Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
        Err(error) => Err(ProcessJobError::operational(format!(
            "killing supervised process group {}: {error}",
            pgid.as_raw_nonzero()
        ))),
    }
}

/// Reap everything currently waitable, returning true only at `ECHILD`.
fn reap_descendants_once(pgid: Pid) -> Result<bool, ProcessJobError> {
    loop {
        match rustix::process::waitpgid(pgid, WaitOptions::NOHANG) {
            Ok(Some((_pid, _status))) => continue,
            Ok(None) => return Ok(false),
            Err(rustix::io::Errno::CHILD) => {
                #[cfg(test)]
                tests::note_group_retirement();
                return Ok(true);
            }
            Err(error) => {
                return Err(ProcessJobError::operational(format!(
                    "reaping descendants from supervised process group {}: {error}",
                    pgid.as_raw_nonzero()
                )));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn security_sec75_continuously_readable_pipes_yield_for_cancellation_and_reaping() {
        // Model a writer that always has another byte ready. A finite sentinel
        // makes an unbounded drain fail deterministically instead of hanging CI.
        struct BusyPipe(usize);
        impl Read for BusyPipe {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.0 == 1024 {
                    return Ok(0);
                }
                buf[0] = self.0 as u8;
                self.0 += 1;
                Ok(1)
            }
        }

        for (name, limit, stop) in [("stderr", Some(3), false), ("stdout", None, true)] {
            let mut pipe = BusyPipe(0);
            let mut retained = Vec::new();
            loop {
                let before = pipe.0;
                let state = drain_pipe(&mut pipe, &mut retained, limit, stop).unwrap();
                let reads = pipe.0 - before;
                assert!(reads <= 64, "{name} monopolized one turn for {reads} reads");
                if matches!(state, DrainState::Eof) {
                    break;
                }
                assert!(!matches!(state, DrainState::Exceeded));
                assert!(reads > 0, "{name} made no progress");
            }
            assert_eq!(pipe.0, 1024);
            let expected: Vec<_> = (0..limit.unwrap_or(1024)).map(|n| n as u8).collect();
            assert_eq!(retained, expected, "{name} lost or duplicated bytes");
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum GroupEvent {
        SignalWhileLeaderWaitable,
        SignalAfterReap,
        Retired,
    }

    // Installed on just the dedicated worker for each SEC-72 test. The
    // controlled children exit on their own. Never send a real signal to a
    // potentially recycled group, even when exercising a broken supervisor.
    thread_local! {
        static SIGNAL_PROBE: std::cell::OnceCell<std::sync::mpsc::Sender<GroupEvent>> =
            const { std::cell::OnceCell::new() };
    }

    pub(super) fn intercept_group_signal(pgid: Pid) -> bool {
        use rustix::process::{WaitId, WaitIdOptions, waitid};
        SIGNAL_PROBE.with(|probe| {
            let Some(tx) = probe.get() else { return false };
            let flags = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
            let event = match waitid(WaitId::Pid(pgid), flags) {
                Ok(_) => GroupEvent::SignalWhileLeaderWaitable,
                Err(rustix::io::Errno::CHILD) => GroupEvent::SignalAfterReap,
                Err(error) => panic!("checking leader ownership: {error}"),
            };
            let _ = tx.send(event);
            true
        })
    }

    pub(super) fn note_group_retirement() {
        SIGNAL_PROBE.with(|probe| {
            if let Some(tx) = probe.get() {
                let _ = tx.send(GroupEvent::Retired);
            }
        });
    }

    fn signal_probe() -> (PreSpawnGate, std::sync::mpsc::Receiver<GroupEvent>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let gate = Box::new(move || {
            SIGNAL_PROBE.with(|probe| probe.set(tx).unwrap());
            true
        });
        (gate, rx)
    }

    #[test]
    fn sec72_normal_exit_signals_before_reaping_the_group_leader() {
        let (gate, events) = signal_probe();
        let (tx, _rx) = mpsc::channel(1);
        let job = ProcessJobRegistry::default()
            .start_streaming(
                "sec72-retirement",
                ProcessJobSpec {
                    program: "sh".into(),
                    args: vec!["-c".into(), "exit 0".into()],
                    environment: vec![],
                    stdout_limit: Some(2),
                    stderr_limit: 1024,
                },
                tx,
                Some(gate),
            )
            .unwrap();
        assert!(job.wait().unwrap().status.success());
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [GroupEvent::SignalWhileLeaderWaitable, GroupEvent::Retired]
        );
    }

    #[test]
    fn sec72_cleanup_never_resignals_after_reaping_the_leader() {
        use rustix::process::{WaitId, WaitIdOptions, waitid};
        std::thread::spawn(|| {
            let (gate, events) = signal_probe();
            assert!(gate());
            let child = std::process::Command::new("sh")
                .args(["-c", "exit 0"])
                .process_group(0)
                .spawn()
                .unwrap();
            let mut group = OwnedProcessGroup::new(child);
            // Hold the zombie until cleanup. The probe suppresses real
            // signals, so the child must be able to finish independently.
            waitid(
                WaitId::Pid(group.pgid),
                WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
            )
            .unwrap()
            .unwrap();
            group.kill_and_reap("sec72-cleanup").unwrap();
            assert!(group.is_child_free());
            assert_eq!(
                events.try_iter().collect::<Vec<_>>(),
                [GroupEvent::SignalWhileLeaderWaitable, GroupEvent::Retired]
            );
        })
        .join()
        .unwrap();
    }

    #[test]
    fn sec72_delayed_stream_overrun_never_signals_a_retired_group() {
        let release = unique_marker("sec72-release");
        let (gate, events) = signal_probe();
        let (tx, mut rx) = mpsc::channel(1);
        tx.try_send(Vec::new()).unwrap();
        let job = ProcessJobRegistry::default()
            .start_streaming(
                "sec72-overrun",
                ProcessJobSpec {
                    program: "sh".into(),
                    args: vec![
                        "-c".into(),
                        r#"printf A
                       n=0
                       while [ ! -f "$1" ]; do
                           n=$((n+1))
                           [ "$n" -lt 1000 ] || exit 1
                           sleep 0.01
                       done
                       printf BC"#
                            .into(),
                        "sec72".into(),
                        release.clone().into_os_string(),
                    ],
                    environment: vec![],
                    stdout_limit: Some(2),
                    stderr_limit: 1024,
                },
                tx,
                Some(gate),
            )
            .unwrap();
        // A is pending and cannot leave the worker. BC will stay in the
        // child's pipe until the reader makes room after group retirement.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !job.control.stream_backpressured.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < deadline,
                "first byte did not block"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        std::fs::write(&release, []).unwrap();
        while events.recv_timeout(Duration::from_secs(5)).unwrap() != GroupEvent::Retired {}
        std::fs::remove_file(release).unwrap();
        assert!(rx.try_recv().unwrap().is_empty());
        let mut bytes = Vec::new();
        while let Some(chunk) = rx.blocking_recv() {
            bytes.extend(chunk);
        }
        let output = job.wait().unwrap();
        assert!(output.status.success());
        assert!(output.stdout_exceeded_limit);
        assert_eq!(output.stdout_bytes_read, 3);
        assert_eq!(bytes, b"AB");
        assert_eq!(
            events.try_recv().ok(),
            None,
            "signal after group retirement"
        );
    }

    fn unique_marker(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "nix-p2p-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    /// TASK-297 HIGH-A (the exploit closer): a job CANCELLED before its subprocess is spawned MUST
    /// NOT consult the pre-spawn gate - i.e. the amplification charge never fires for work that never
    /// spawned. The barrier parks the worker BEFORE the launch mutex; the test cancels while it is
    /// parked, then releases it, so the launch-mutex cancel check provably runs before the gate.
    ///
    /// MUTATION: move the `pre_spawn` gate call ABOVE the `launch.cancelled` check in
    /// `run_worker_inner` (or out of the launch-mutex critical section) and this reddens - a
    /// cancelled-before-spawn job would then charge, re-opening the "charge without spawn" global-fill.
    #[test]
    fn a_cancel_before_spawn_never_consults_the_pre_spawn_gate() {
        let label = "task297-cancel-before-spawn-gate";
        let (reached_rx, proceed_tx) = arm_pre_launch_barrier(label);
        let gate_calls = Arc::new(AtomicUsize::new(0));
        let gate_calls_worker = Arc::clone(&gate_calls);
        let marker = unique_marker("cancel-before-spawn-marker");
        let _ = std::fs::remove_file(&marker);

        let registry = ProcessJobRegistry::default();
        let (stdout_tx, _stdout_rx) = mpsc::channel(1);
        let job = registry
            .start_streaming(
                label,
                ProcessJobSpec {
                    program: PathBuf::from("sh"),
                    // If this ever spawns, it leaves a marker file: the test asserts it never does.
                    args: vec![
                        OsString::from("-c"),
                        OsString::from(format!("touch {}", marker.display())),
                    ],
                    environment: Vec::new(),
                    stdout_limit: Some(1024),
                    stderr_limit: 1024,
                },
                stdout_tx,
                Some(Box::new(move || {
                    gate_calls_worker.fetch_add(1, Ordering::SeqCst);
                    true
                })),
            )
            .expect("start streaming job");

        // Worker is parked at the pre-launch barrier (before the cancel check and the gate).
        reached_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker reached the pre-launch barrier");
        // Cancel while parked: the launch-mutex check will observe `cancelled == true`.
        job.cancel();
        // Release the worker: it enters the launch mutex, sees the cancel, and returns BEFORE the gate.
        proceed_tx.send(()).expect("release the parked worker");

        let result = job.wait();
        assert!(
            result.is_err(),
            "a cancel-before-spawn job returns an error and spawns nothing"
        );
        assert_eq!(
            gate_calls.load(Ordering::SeqCst),
            0,
            "the pre-spawn gate (the amplification charge) must NOT be consulted when the job is \
             cancelled before the subprocess spawn"
        );
        assert!(
            !marker.exists(),
            "the subprocess must never spawn when cancelled before spawn"
        );
    }

    /// Closing the streaming stdout receiver before the worker enters the launch
    /// mutex MUST NOT consult `PreSpawnGate` or spawn a subprocess.
    #[test]
    fn a_closed_stdout_receiver_before_spawn_never_consults_the_pre_spawn_gate() {
        let label = "closed-stdout-before-spawn-gate";
        let (reached_rx, proceed_tx) = arm_pre_launch_barrier(label);
        let gate_calls = Arc::new(AtomicUsize::new(0));
        let gate_calls_worker = Arc::clone(&gate_calls);
        let marker = unique_marker("closed-stdout-before-spawn-marker");
        let _ = std::fs::remove_file(&marker);

        let registry = ProcessJobRegistry::default();
        let (stdout_tx, stdout_rx) = mpsc::channel(1);
        let job = registry
            .start_streaming(
                label,
                ProcessJobSpec {
                    program: PathBuf::from("sh"),
                    args: vec![
                        OsString::from("-c"),
                        OsString::from(format!("touch {}", marker.display())),
                    ],
                    environment: Vec::new(),
                    stdout_limit: Some(1024),
                    stderr_limit: 1024,
                },
                stdout_tx,
                Some(Box::new(move || {
                    gate_calls_worker.fetch_add(1, Ordering::SeqCst);
                    true
                })),
            )
            .expect("start streaming job");

        reached_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker reached the pre-launch barrier");
        // Abandon the consumer without calling job.cancel().
        drop(stdout_rx);
        proceed_tx.send(()).expect("release the parked worker");

        let result = job.wait();
        assert!(
            result.is_err(),
            "a streaming job with a closed stdout receiver before spawn must return an error"
        );
        assert_eq!(
            gate_calls.load(Ordering::SeqCst),
            0,
            "the pre-spawn gate must not be consulted when stdout receiver is already closed"
        );
        assert!(
            !marker.exists(),
            "the subprocess must never spawn when stdout receiver is already closed"
        );
    }

    /// TASK-297 HIGH-A: a pre-spawn gate that DECLINES (returns `false`, e.g. an over-cap
    /// amplification cap) provably PREVENTS the subprocess spawn - no child runs, and the job surfaces
    /// a declined error that is NOT recorded as an operational failure.
    ///
    /// MUTATION: ignore the gate's `false` return (always spawn) and the marker file appears - RED.
    #[test]
    fn a_declined_pre_spawn_gate_prevents_the_subprocess_spawn() {
        let marker = unique_marker("declined-gate-marker");
        let _ = std::fs::remove_file(&marker);

        let registry = ProcessJobRegistry::default();
        let (stdout_tx, _stdout_rx) = mpsc::channel(1);
        let job = registry
            .start_streaming(
                "task297-declined-gate",
                ProcessJobSpec {
                    program: PathBuf::from("sh"),
                    args: vec![
                        OsString::from("-c"),
                        OsString::from(format!("touch {}", marker.display())),
                    ],
                    environment: Vec::new(),
                    stdout_limit: Some(1024),
                    stderr_limit: 1024,
                },
                stdout_tx,
                // Decline the spawn unconditionally.
                Some(Box::new(|| false)),
            )
            .expect("start streaming job");

        let result = job.wait();
        assert!(
            result.is_err(),
            "a declined pre-spawn gate must fail the job (nothing produced)"
        );
        assert!(
            !registry
                .recorded_failures()
                .iter()
                .any(|failure| failure.contains("declined")),
            "a declined spawn is not an operational fault and must not enter the failure latch"
        );
        // Give any (erroneously) spawned child a moment to create the marker, then assert it did not.
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            !marker.exists(),
            "a declined pre-spawn gate must prevent the subprocess spawn entirely"
        );
    }

    /// The stale-PGID race closer: `cancel()` must only REQUEST termination - the owning
    /// worker thread is the sole signaller, and no bare PGID ever crosses to the cancelling
    /// thread. Deterministic interleave: the worker parks the instant it owns the fresh
    /// process group (its supervision loop provably cannot run), the test waits for the
    /// group leader to publish its PID, cancels, and proves the group is STILL ALIVE - no
    /// out-of-band signal raced the parked owner. Releasing the worker then proves the
    /// request IS honoured: the loop kills the group and the job completes. OLD SHAPE
    /// (cancel() copied `launch.pgid` and signalled it outside the lock) reddens the first
    /// assertion: the cancel kills the live group even though its owner is parked - and
    /// that same out-of-band signal, interleaved with the owner's reap instead of a park,
    /// can land on a REUSED process-group ID.
    #[test]
    fn a_cancel_only_requests_the_owner_worker_is_the_sole_signaller() {
        let label = "cancel-only-requests-owner-signals";
        let (reached_rx, proceed_tx) = arm_post_spawn_park(label);
        let pidfile = unique_marker("sole-signaller-leader-pid");
        let _ = std::fs::remove_file(&pidfile);

        let registry = ProcessJobRegistry::default();
        let job = registry
            .start(
                label,
                ProcessJobSpec {
                    program: PathBuf::from("sh"),
                    args: vec![
                        OsString::from("-c"),
                        OsString::from(format!("echo $$ > {}; sleep 60", pidfile.display())),
                    ],
                    environment: Vec::new(),
                    stdout_limit: Some(1024),
                    stderr_limit: 1024,
                },
            )
            .expect("start job");

        reached_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker parked owning the fresh process group");
        let leader = loop {
            match std::fs::read_to_string(&pidfile) {
                Ok(raw) if !raw.trim().is_empty() => break raw.trim().to_string(),
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
        };
        // The spawned shell IS the process-group leader (spawn uses process_group(0)).
        // A killed-but-unreaped leader is a ZOMBIE whose /proc entry still exists, so
        // "alive" means: present AND not in state Z.
        let leader_alive = || {
            std::fs::read_to_string(format!("/proc/{leader}/stat"))
                .ok()
                // The comm field may contain spaces/parens; the state char follows the last ')'.
                .and_then(|stat| stat.rsplit(')').next().map(|fields| fields.to_string()))
                .and_then(|fields| fields.split(' ').nth(1).map(|state| state != "Z"))
                .unwrap_or(false)
        };
        assert!(
            leader_alive(),
            "the group leader is running while its owner is parked"
        );

        // THE BITE: cancel while the sole signaller provably cannot act. The group must
        // survive - no other thread may signal the group's ID out of band.
        job.cancel();
        std::thread::sleep(Duration::from_millis(250));
        assert!(
            leader_alive(),
            "cancel() must only request; the parked owner worker is the sole signaller"
        );

        // The request IS honoured once the owner runs: kill, reap, completion.
        let _ = proceed_tx.send(());
        let output = job
            .wait()
            .expect("job completes after the owner acts on the cancel");
        assert!(!output.status.success());
        assert!(
            !leader_alive(),
            "the owner worker kills the group once it observes the cancel"
        );

        let _ = std::fs::remove_file(&pidfile);
    }

    /// TASK-297 HIGH-A (positive control): an ADMITTING pre-spawn gate is consulted EXACTLY once and
    /// the subprocess then spawns and runs to completion. Pins the gate ON the real spawn path, so a
    /// mutation that drops the gate call (never charges) reddens the count here.
    #[test]
    fn a_pre_spawn_gate_admitting_runs_exactly_once_then_spawns() {
        let gate_calls = Arc::new(AtomicUsize::new(0));
        let gate_calls_worker = Arc::clone(&gate_calls);

        let registry = ProcessJobRegistry::default();
        let (stdout_tx, stdout_rx) = mpsc::channel(1);
        let job = registry
            .start_streaming(
                "task297-admit-gate",
                ProcessJobSpec {
                    program: PathBuf::from("sh"),
                    args: vec![OsString::from("-c"), OsString::from("printf ADMITTED")],
                    environment: Vec::new(),
                    stdout_limit: Some(1024),
                    stderr_limit: 1024,
                },
                stdout_tx,
                Some(Box::new(move || {
                    gate_calls_worker.fetch_add(1, Ordering::SeqCst);
                    true
                })),
            )
            .expect("start streaming job");

        // Drain stdout so the one-chunk stream cannot backpressure the worker to completion.
        let mut stdout_rx = stdout_rx;
        let mut collected = Vec::new();
        while let Some(chunk) = stdout_rx.blocking_recv() {
            collected.extend_from_slice(&chunk);
        }
        let output = job.wait().expect("admitted job runs to completion");
        assert!(output.status.success(), "the spawned subprocess exits 0");
        assert_eq!(
            collected, b"ADMITTED",
            "the admitted subprocess produced its output"
        );
        assert_eq!(
            gate_calls.load(Ordering::SeqCst),
            1,
            "an admitting pre-spawn gate is consulted exactly once, at the spawn"
        );
    }

    #[test]
    fn ready_stream_chunks_are_forwarded_without_polling_sleeps() {
        let (tx, mut rx) = mpsc::channel(64);
        let job = ProcessJobRegistry::default()
            .start_streaming(
                "ready-output",
                ProcessJobSpec {
                    program: PathBuf::from("head"),
                    args: vec!["-c".into(), "131072".into(), "/dev/zero".into()],
                    environment: Vec::new(),
                    stdout_limit: Some(131072),
                    stderr_limit: 1024,
                },
                tx,
                None,
            )
            .unwrap();
        let control = job.control.clone();
        let mut bytes = 0;
        while let Some(chunk) = rx.blocking_recv() {
            bytes += chunk.len();
        }
        assert!(job.wait().unwrap().status.success());
        assert_eq!(bytes, 131072);
        assert!(!control.slept_with_ready_output.load(Ordering::Acquire));
    }

    #[test]
    fn cancellation_reaps_with_a_full_stream_receiver() {
        let registry = ProcessJobRegistry::default();
        let (stdout_tx, held_full_receiver) = mpsc::channel(1);
        let job = registry
            .start_streaming(
                "full-stream-cancel-regression",
                ProcessJobSpec {
                    program: PathBuf::from("sh"),
                    args: vec![
                        OsString::from("-c"),
                        OsString::from("dd if=/dev/zero bs=65536 count=8 2>/dev/null; sleep 60"),
                    ],
                    environment: Vec::new(),
                    stdout_limit: Some(1024 * 1024),
                    stderr_limit: 1024,
                },
                stdout_tx,
                None,
            )
            .expect("start streaming process");

        // Keep the receiver alive but deliberately never drain it. Prove both
        // preconditions rather than sleeping and hoping: the channel is full,
        // and the worker has hit `TrySendError::Full` while retaining its one
        // permitted pending chunk.
        let full_deadline = std::time::Instant::now() + Duration::from_secs(2);
        while held_full_receiver.len() != held_full_receiver.max_capacity()
            || !job.control.stream_backpressured.load(Ordering::Acquire)
        {
            assert!(
                std::time::Instant::now() < full_deadline,
                "stream did not reach a proven full+pending state"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        job.cancel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done_tx.send(job.wait());
        });
        let result = done_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("cancellation must reap despite the full retained receiver");
        let output = result.expect("SIGKILL cleanup itself remains operational");
        assert!(
            !output.status.success(),
            "cancelled child must not report success"
        );
        assert_eq!(
            registry.active_len(),
            0,
            "child-free job unregisters exactly once"
        );
    }

    /// A stdout overrun alone must kill the whole group promptly, without an external cancel:
    /// the producer and its descendant would otherwise run for 60 s, and a stderr writer that
    /// never pauses must not delay the kill. The allowed prefix still reaches the consumer.
    #[test]
    fn a_stdout_overrun_kills_a_live_group_with_busy_stderr_and_keeps_the_prefix() {
        let pid_file = unique_marker("overrun-kill-descendant-pid");
        let _ = std::fs::remove_file(&pid_file);
        let registry = ProcessJobRegistry::default();
        let (stdout_tx, mut stdout_rx) = mpsc::channel(1);
        let job = registry
            .start_streaming(
                "overrun-kill-regression",
                ProcessJobSpec {
                    program: PathBuf::from("sh"),
                    args: vec![
                        OsString::from("-c"),
                        OsString::from(
                            "sleep 60 & printf %s $! > \"$1\"; cat /dev/zero >&2 & \
                             head -c 101 /dev/zero; sleep 60",
                        ),
                        OsString::from("overrun-kill"),
                        pid_file.as_os_str().to_owned(),
                    ],
                    environment: Vec::new(),
                    stdout_limit: Some(100),
                    stderr_limit: 1024,
                },
                stdout_tx,
                None,
            )
            .expect("start streaming process");
        let drain = std::thread::spawn(move || {
            let mut collected = Vec::new();
            while let Some(chunk) = stdout_rx.blocking_recv() {
                collected.extend_from_slice(&chunk);
            }
            collected
        });
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done_tx.send(job.wait());
        });
        let output = done_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("the overrun itself must kill the group; nothing else ends it for 60 s")
            .expect("SIGKILL cleanup itself remains operational");
        assert!(output.stdout_exceeded_limit);
        assert_eq!(output.stdout_bytes_read, 101);
        assert!(
            !output.status.success(),
            "the killed producer must not report success"
        );
        assert_eq!(
            drain.join().expect("drain thread").len(),
            100,
            "exactly the limit reaches the consumer"
        );
        let descendant = std::fs::read_to_string(&pid_file).expect("descendant pid published");
        assert!(
            !PathBuf::from(format!("/proc/{}", descendant.trim())).exists(),
            "descendant {descendant} survived the overrun kill"
        );
        assert_eq!(registry.active_len(), 0, "child-free job unregisters");
        let _ = std::fs::remove_file(pid_file);
    }

    /// A limit overrun keeps the allowed prefix pending for the consumer, but an external cancel
    /// still drops it: a consumer that never drains cannot hold the job open after cancel.
    #[test]
    fn cancellation_drops_a_pending_overrun_prefix_for_a_non_draining_receiver() {
        let release = unique_marker("overrun-pending-release");
        let _ = std::fs::remove_file(&release);
        let registry = ProcessJobRegistry::default();
        let (stdout_tx, held_full_receiver) = mpsc::channel(1);
        let job = registry
            .start_streaming(
                "overrun-pending-cancel-regression",
                ProcessJobSpec {
                    program: PathBuf::from("sh"),
                    // Two atomic writes: the first fills the one-slot channel, the second
                    // crosses the 100-byte limit carrying 50 allowed bytes.
                    args: vec![
                        OsString::from("-c"),
                        OsString::from(
                            "head -c 50 /dev/zero; while [ ! -e \"$1\" ]; do sleep 0.01; done; \
                             head -c 537 /dev/zero",
                        ),
                        OsString::from("overrun-pending-cancel"),
                        release.as_os_str().to_owned(),
                    ],
                    environment: Vec::new(),
                    stdout_limit: Some(100),
                    stderr_limit: 1024,
                },
                stdout_tx,
                None,
            )
            .expect("start streaming process");

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while held_full_receiver.len() != held_full_receiver.max_capacity() {
            assert!(
                std::time::Instant::now() < deadline,
                "first chunk did not fill the channel"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        std::fs::write(&release, b"").expect("release the crossing write");
        while !job.control.stream_backpressured.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < deadline,
                "the overrun prefix never became a pending chunk behind the full channel"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        job.cancel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done_tx.send(job.wait());
        });
        let output = done_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("cancel must finish the job despite the pending overrun prefix")
            .expect("SIGKILL cleanup itself remains operational");
        assert!(output.stdout_exceeded_limit);
        assert_eq!(output.stdout_bytes_read, 101);
        assert_eq!(registry.active_len(), 0, "child-free job unregisters");
        drop(held_full_receiver);
        let _ = std::fs::remove_file(release);
    }

    #[test]
    fn post_spawn_panic_reaps_child_and_grandchild_before_unregistering() {
        let suffix = format!(
            "{}-{}",
            std::process::id(),
            JOB_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let pid_file = std::env::temp_dir().join(format!("nix-p2p-post-spawn-panic-{suffix}.pids"));
        let label = format!("post-spawn-panic-regression-{suffix}");
        arm_post_spawn_panic(label.clone(), pid_file.clone());

        let registry = ProcessJobRegistry::default();
        let job = registry
            .start(
                label,
                ProcessJobSpec {
                    program: PathBuf::from("sh"),
                    args: vec![
                        OsString::from("-c"),
                        OsString::from(
                            "(while :; do sleep 60; done) & grand=$!; \
                             printf '%s %s\\n' \"$$\" \"$grand\" > \"$1\"; wait",
                        ),
                        OsString::from("nix-p2p-post-spawn-panic-helper"),
                        pid_file.as_os_str().to_owned(),
                    ],
                    environment: Vec::new(),
                    stdout_limit: Some(1),
                    stderr_limit: 1024,
                },
            )
            .expect("registered panic-path process worker");
        assert_eq!(registry.active_len(), 1);

        let error = job
            .wait()
            .expect_err("deterministic post-spawn panic must fail loudly");
        assert!(
            error
                .to_string()
                .contains("deterministic panic after process-group publication"),
            "unexpected worker error: {error}"
        );

        let unregister_deadline = std::time::Instant::now() + Duration::from_secs(2);
        while registry.active_len() != 0 {
            assert!(
                std::time::Instant::now() < unregister_deadline,
                "child-free worker did not unregister"
            );
            std::thread::sleep(Duration::from_millis(1));
        }

        let raw_pids = std::fs::read_to_string(&pid_file)
            .expect("helper published direct-child and grandchild PIDs");
        let pids = raw_pids
            .split_whitespace()
            .map(|raw| raw.parse::<i32>().expect("decimal helper PID"))
            .collect::<Vec<_>>();
        assert_eq!(pids.len(), 2);
        for pid in &pids {
            assert!(
                !PathBuf::from(format!("/proc/{pid}")).exists(),
                "panic-path supervised PID {pid} remains alive or zombie after unregister"
            );
        }

        let pgid = Pid::from_raw(pids[0]).expect("spawned shell PID is nonzero");
        assert!(
            reap_descendants_once(pgid).expect("postcondition waitpgid succeeds"),
            "same-PGID descendant remains waitable after registry removal"
        );
        let failures = registry.recorded_failures();
        assert_eq!(failures.len(), 1, "panic is latched exactly once");
        assert!(failures[0].contains("worker panicked"), "{failures:?}");
        let _ = std::fs::remove_file(pid_file);
    }
}
