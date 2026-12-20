//! Bao-authenticated NAR transfer over the wholesale
//! `/nix-p2p/<scope>/nar/4` libp2p-stream protocol.
//!
//! The response declares exact RawNarV1 size and one response-global codec, then carries a
//! full-range Bao preorder traversal over fixed 64-KiB raw leaves. Parent pairs stay raw;
//! zstd uses one independently bounded frame per leaf. A fetch exposes each non-final leaf
//! only after Bao authenticates it against the requested [`Blake3Digest`], and withholds final
//! completion until `N4OK` plus clean FIN. Only v4 is registered; falling back to v3 would drop
//! this security property.
//!
//! Process-backed serving avoids a second child spawn when the declared NAR fits within
//! [`INLINE_PASS1_BUFFER_MAX`] (4 MiB): pass 1 computes the declared-size-derived ephemeral
//! outboard while teeing stdout into an exact-sized in-memory buffer, verifies exact EOF,
//! exit zero, and the requested root before `STATUS_NAR`, and pass 2 authenticates and frames
//! directly from that buffer. Larger process-backed NARs stay on bounded two-pass streaming
//! regeneration (pass 2 replays the source without retaining the whole NAR in memory).
//! One absolute serve deadline covers request parsing, both passes, socket backpressure,
//! COMPLETE, and FIN; cancellation kills and reaps owned process groups under a separately
//! bounded measured tail.
//!
//! The SMALL-STORE-PATH exception: a NAR within the in-process bound
//! ([`peer_fabric::nar_dump::IN_PROCESS_MAX_BYTES`]) is planned INERTLY (path + verified size)
//! and serialised ONCE at serve time on a `spawn_blocking` worker, only after admission and
//! one regeneration charge - a LAN peer is then faster than a WAN round trip to a binary
//! cache. The produced bytes re-enter the resident-Memory write path, so the wire contract
//! and Bao guarantees are unchanged.
//!
//! The transport pipeline is bounded to codec/process chunks, one encoded leaf, one
//! transport-owned verified raw leaf, and O(tree depth), plus the provider's ephemeral outboard.
//! The raw-leaf bound assumes pull discipline: the verifier advances only when the caller asks
//! for the next leaf, but returned [`bytes::Bytes`] can of course be cloned and retained by that
//! caller. [`VerifiedNarStream`] is a crate-internal bounded handoff; TASK-62 still must expose it
//! through `peer-fabric::NarStream`, connect that public stream to HTTP, and measure the real
//! consumer high-water mark. The current [`crate::transport::Libp2pTransport`] compatibility path
//! collects verified leaves into one `Vec`, so socket-to-HTTP memory remains O(N) until TASK-62.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use tokio::sync::Semaphore;

use futures::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use libp2p::PeerId;
use proc_supervisor::{
    PreSpawnGate, ProcessCleanupTicket, SupervisedProcessCompletion, SupervisedProcessStream,
    TaskSupervisorHandle,
};

use peer_fabric::{
    Blake3Digest, ServeBudget, ServeCodecPolicy, SignedNarSize, TransferError, WireCodec,
    negotiate_serve_codec,
};
// The fetch-side in-flight meter and the substrate-neutral streaming contract
// ([`NarChunkSource`]) are consumed by the SHIPPED streaming reader
// (`open_nar_response_stream` -> [`MeteredNarStream`]), promoted from the inc1
// `#[cfg(test)]` design validation to the shipped serve path in TASK-62 inc3.
use peer_fabric::{InflightMeter, NarChunkSource};

use crate::nar_v4;

/// The fallback ceiling on a NAR response when FETCH has no signed/caller-provided
/// `expected_size`. It is the cold-start peer-triggerable-OOM guard: an untrusted provider
/// that declares a length over this is aborted before allocation.
///
/// The fallback is pinned to the `peer_fabric` serve default single-NAR ceiling
/// ([`ServeBudget::default().max_nar_bytes_uncompressed_nar`] = 256 MiB), asserted by
/// `max_response_cap_tracks_the_serve_default` so the two cannot silently drift when
/// TASK-120 moves the authoritative default. It is not an absolute ceiling when a caller
/// supplies `Some(expected_size)`: that exact size is the cap, even above 256 MiB, so an
/// explicitly configured larger serve remains fetchable when its signed size is known.
/// Only a cold-start `expected_size == None` fetch above this fallback hard-fails.
pub const MAX_NAR_RESPONSE_BYTES: u64 = 256 * 1024 * 1024;

/// Maximum declared raw NAR size for which a process-backed serve tees Pass-1 stdout into
/// an exact-sized in-memory buffer so Pass 2 encodes directly from memory without spawning
/// the producer process a second time. Larger NARs stay on two-pass streaming regeneration.
pub(crate) const INLINE_PASS1_BUFFER_MAX: u64 = 4 * 1024 * 1024;

// Response status bytes.
const STATUS_NOT_HELD: u8 = 0;
const STATUS_NAR: u8 = 1;
const STATUS_DECLINED: u8 = 2;

/// Why a serve request was DECLINED before (or instead of) producing bytes. Carried on
/// the wire as a single reason byte purely for the caller's log; a decline always fails
/// the fetch (a corrupt/over-budget provider is skipped, never trusted).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclineReason {
    /// The declared NAR size is over [`ServeBudget::max_nar_bytes_uncompressed_nar`].
    TooLarge,
    /// Admitting it would push in-flight bytes over the budget's in-flight ceiling.
    Busy,
    /// The supplier could not produce the bytes (a source error).
    SupplyFailed,
    /// The fetcher's `accept` bitmask named no codec this server can honour (TASK-99): a
    /// protocol error, so the server DECLINES rather than shipping a codec the client never
    /// offered (a compliant fetcher always offers raw, so only a broken/hostile peer sees this).
    NoCommonCodec,
}

impl DeclineReason {
    fn wire(self) -> u8 {
        match self {
            DeclineReason::TooLarge => 0,
            DeclineReason::Busy => 1,
            DeclineReason::SupplyFailed => 2,
            DeclineReason::NoCommonCodec => 3,
        }
    }

    fn from_wire(byte: u8) -> DeclineReason {
        // An unknown reason byte from an untrusted peer is coerced to SupplyFailed: the
        // decline fails the fetch either way, so the exact category is only advisory.
        match byte {
            0 => DeclineReason::TooLarge,
            1 => DeclineReason::Busy,
            3 => DeclineReason::NoCommonCodec,
            _ => DeclineReason::SupplyFailed,
        }
    }
}

impl std::fmt::Display for DeclineReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            DeclineReason::TooLarge => "declared NAR exceeds the serve per-NAR budget",
            // `Busy` is the wire-coalesced decline: the provider sends it for ANY of its serve
            // budgets (in-flight uncompressed bytes, the egress-rate window, a regenerate
            // amplification cap), and the reason byte does not say which. The name must not
            // assert a bound the decliner did not name: which budget tripped is in the
            // provider's serve_decline log, never on this wire.
            DeclineReason::Busy => "declined Busy: a provider serve budget is full",
            DeclineReason::SupplyFailed => "supplier could not produce the NAR",
            DeclineReason::NoCommonCodec => "no common NAR codec in the fetcher's accept set",
        })
    }
}

/// A fetch response the [`ServeGate`] produces for one inbound request. `Nar` carries the
/// raw (uncompressed) NAR bytes; `/nar/4` Bao-authenticates each leaf against the requested
/// BLAKE3 before use and requires terminal COMPLETE + clean FIN.
/// This is the SERVER-SIDE outcome type; on the wire it is framed by [`write_response`].
#[derive(Debug, Clone)]
pub enum NarResponse {
    /// The provider does not hold this content identity.
    NotHeld,
    /// The provider declined to serve it (over budget / supply error).
    Declined(DeclineReason),
    /// The raw NAR bytes.
    Nar(Arc<Vec<u8>>),
}

// -------------------------------------------------------------------------
// `/nar/4` changes only the churnable transport framing. The addressed unit remains exact
// RawNarV1 keyed by BLAKE3; response-global compression never changes the content identity.
//
// Wire form (over one raw substream of `/nix-p2p/<scope>/nar/4`):
//   Request  = 32 raw digest bytes + 1 `accept` byte (the codec bitmask the FETCHER can
//              decode: bit0=raw mandatory, bit1=zstd, bit2=LZ4). It keeps the write half open as the
//              "still interested" signal raced by `serve_stream`.
//   Response = 1 status byte, then:
//     * `0` NotHeld  - nothing follows; clean FIN.
//     * `1` Nar      - 1 codec byte + raw_size u64 LE, canonical full-range Bao preorder:
//                      raw 64-byte parent pairs; each raw leaf verbatim, or for zstd/LZ4 a bounded
//                      u32 LE length plus one independent frame. `N4OK`, then clean FIN.
//     * `2` Declined - 1 reason byte (for the caller's log; the fetch still fails).
// -------------------------------------------------------------------------

/// Socket-pump chunk size. Channels are capacity one and the decoder additionally bounds one
/// encoded leaf and one raw leaf; this is not the compatibility collector's O(N) allocation.
const NAR_STREAM_CHUNK: usize = 64 * 1024;

/// Bao hashing/verification is synchronous and intentionally runs off the async
/// runtime. Independent fixed pools bound serve/proof workers and fetch verifiers.
/// They must remain independent: a serve encoder can wait on socket backpressure,
/// while its reciprocal fetch must be able to start a verifier and drain that
/// socket. One shared pool creates a circular-wait deadlock under saturation.
// Preserve the prior 64-worker capacity independently in each direction. A
// 32/32 split would avoid the deadlock but silently halve pure-serve and
// pure-fetch capacity without measurement; TASK-247 owns higher-concurrency
// tuning/evidence. The combined ceiling is still explicit and finite (128).
const BAO_SERVE_WORKER_MAX_CONCURRENT: usize = 64;
const BAO_FETCH_WORKER_MAX_CONCURRENT: usize = 64;

struct BaoWorkerPools {
    serve: Arc<Semaphore>,
    fetch: Arc<Semaphore>,
}

impl BaoWorkerPools {
    fn new(serve: usize, fetch: usize) -> Self {
        assert!(serve > 0, "Bao serve worker pool must not be empty");
        assert!(fetch > 0, "Bao fetch worker pool must not be empty");
        Self {
            serve: Arc::new(Semaphore::new(serve)),
            fetch: Arc::new(Semaphore::new(fetch)),
        }
    }

    async fn acquire_serve(&self) -> tokio::sync::OwnedSemaphorePermit {
        Arc::clone(&self.serve)
            .acquire_owned()
            .await
            .expect("Bao serve worker semaphore is never closed")
    }

    async fn acquire_fetch(&self) -> tokio::sync::OwnedSemaphorePermit {
        Arc::clone(&self.fetch)
            .acquire_owned()
            .await
            .expect("Bao fetch worker semaphore is never closed")
    }
}

static BAO_WORKER_POOLS: LazyLock<BaoWorkerPools> = LazyLock::new(|| {
    BaoWorkerPools::new(
        BAO_SERVE_WORKER_MAX_CONCURRENT,
        BAO_FETCH_WORKER_MAX_CONCURRENT,
    )
});

const REAP_TAIL_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug)]
enum ProcessServeError {
    /// The authenticated peer is over its per-peer OR global regenerate amplification cap for this
    /// window (TASK-297): declined AT THE SPAWN POINT, before `nix-store --dump` is exec'd, so nothing
    /// is produced. Distinct from `Supply` so the caller writes a `Busy` decline, not `SupplyFailed`.
    AmplificationDeclined,
    /// Source start/replay, exactness, exit, root, or Bao authentication failed.
    Supply(String),
    /// The peer/socket failed after supply had been admitted.
    Transport(String),
}

/// The outcome of [`prepare_process_outboard`]: distinguishes an amplification DECLINE at the spawn
/// point (over-cap -> `Busy`, nothing spawned) from a node-side supply failure (`SupplyFailed`).
enum PrepareError {
    /// Over the per-peer/global amplification cap at spawn time: DECLINE, spawn nothing.
    Declined,
    /// A node-side supply failure (start/replay/root/exit).
    Supply(String),
}

#[derive(Debug)]
enum ResponseWriteError {
    /// Resident bytes, root, or Bao framing did not match the admitted supply.
    Supply(String),
    /// Writing, flushing, or closing the peer stream failed.
    Transport(io::Error),
}

impl std::fmt::Display for ResponseWriteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Supply(why) => write!(formatter, "supply failed: {why}"),
            Self::Transport(error) => write!(formatter, "transport failed: {error}"),
        }
    }
}

#[derive(Clone, Default)]
struct ServeProcessCleanup {
    tickets: Arc<std::sync::Mutex<Vec<ProcessCleanupTicket>>>,
}

impl ServeProcessCleanup {
    fn track(&self, ticket: ProcessCleanupTicket) {
        match self.tickets.lock() {
            Ok(mut tickets) => tickets.push(ticket),
            Err(poisoned) => poisoned.into_inner().push(ticket),
        }
    }

    async fn cancel_and_wait(&self) -> (usize, u128, bool) {
        let tickets = match self.tickets.lock() {
            Ok(tickets) => tickets.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        for ticket in &tickets {
            ticket.cancel();
        }
        let started = std::time::Instant::now();
        let waits = futures::future::join_all(tickets.iter().map(|ticket| ticket.wait_reaped()));
        let completed = tokio::time::timeout(REAP_TAIL_TIMEOUT, waits)
            .await
            .is_ok_and(|results| results.into_iter().all(|result| result.is_ok()));
        (tickets.len(), started.elapsed().as_nanos(), completed)
    }
}

struct BlockingChunkReader {
    receiver: tokio::sync::mpsc::Receiver<io::Result<Vec<u8>>>,
    current: io::Cursor<Vec<u8>>,
    terminal_error: Option<io::Error>,
}

impl BlockingChunkReader {
    fn new(receiver: tokio::sync::mpsc::Receiver<io::Result<Vec<u8>>>) -> Self {
        Self {
            receiver,
            current: io::Cursor::new(Vec::new()),
            terminal_error: None,
        }
    }
}

impl io::Read for BlockingChunkReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.current.position() as usize != self.current.get_ref().len() {
                return self.current.read(buf);
            }
            if let Some(error) = self.terminal_error.take() {
                return Err(error);
            }
            match self.receiver.blocking_recv() {
                Some(Ok(chunk)) if chunk.is_empty() => continue,
                Some(Ok(chunk)) => self.current = io::Cursor::new(chunk),
                Some(Err(error)) => self.terminal_error = Some(error),
                None => return Ok(0),
            }
        }
    }
}

/// Tees bytes read during Pass-1 outboard creation into an in-memory buffer strictly capped
/// at `limit` (`declared_size`), allocating lazily on the first non-empty read so a declined
/// spawn allocates nothing and an overrunning child can never grow the buffer past `limit`.
struct BoundedCaptureReader<R> {
    inner: R,
    captured: Vec<u8>,
    limit: usize,
}

impl<R> BoundedCaptureReader<R> {
    fn new(inner: R, limit: usize) -> Self {
        Self {
            inner,
            captured: Vec::new(),
            limit,
        }
    }

    fn into_captured(self) -> Vec<u8> {
        self.captured
    }
}

impl<R: io::Read> io::Read for BoundedCaptureReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            if self.captured.capacity() == 0 && self.limit > 0 {
                self.captured.reserve_exact(self.limit);
            }
            let remaining = self.limit.saturating_sub(self.captured.len());
            let take = n.min(remaining);
            self.captured.extend_from_slice(&buf[..take]);
        }
        Ok(n)
    }
}

struct BlockingChunkWriter {
    sender: tokio::sync::mpsc::Sender<OwnedWireChunk>,
}

/// One ownership-preserving encoder-to-socket handoff. The encoder waits for
/// `recycle` before it can produce another item, so removing an item from the
/// capacity-one channel is not mistaken for completing its socket write.
struct OwnedWireChunk {
    bytes: Vec<u8>,
    recycle: std::sync::mpsc::Sender<Vec<u8>>,
}

/// Explicit terminal framing between the async socket pump and the blocking
/// Bao verifier. The verifier stream also retains a cancellation sender, so
/// relying on "all senders dropped" for EOF would deadlock successful fetches:
/// the collector cannot call `finish` (and drop that sender) until the
/// verifier has itself observed EOF. Keep transport termination in the data
/// model instead of inferring it from channel ownership.
enum BaoWireItem {
    Data(Vec<u8>),
    Error(io::Error),
    End,
}

struct BlockingBaoWireReader {
    receiver: tokio::sync::mpsc::Receiver<BaoWireItem>,
    current: io::Cursor<Vec<u8>>,
    terminal_error: Option<io::Error>,
    ended: bool,
}

impl BlockingBaoWireReader {
    fn new(receiver: tokio::sync::mpsc::Receiver<BaoWireItem>) -> Self {
        Self {
            receiver,
            current: io::Cursor::new(Vec::new()),
            terminal_error: None,
            ended: false,
        }
    }
}

impl io::Read for BlockingBaoWireReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.current.position() as usize != self.current.get_ref().len() {
                return self.current.read(buf);
            }
            if let Some(error) = self.terminal_error.take() {
                return Err(error);
            }
            if self.ended {
                return Ok(0);
            }
            match self.receiver.blocking_recv() {
                Some(BaoWireItem::Data(chunk)) if chunk.is_empty() => continue,
                Some(BaoWireItem::Data(chunk)) => self.current = io::Cursor::new(chunk),
                Some(BaoWireItem::Error(error)) => {
                    self.terminal_error = Some(error);
                    self.ended = true;
                }
                Some(BaoWireItem::End) => self.ended = true,
                None => {
                    self.terminal_error = Some(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Bao wire sender disappeared without explicit transport End",
                    ));
                    self.ended = true;
                }
            }
        }
    }
}

impl BlockingChunkWriter {
    fn new(sender: tokio::sync::mpsc::Sender<OwnedWireChunk>) -> Self {
        Self { sender }
    }
}

impl nar_v4::OwnedWireSink for BlockingChunkWriter {
    fn write_owned(&mut self, bytes: Vec<u8>) -> io::Result<Vec<u8>> {
        let (recycle, recycled) = std::sync::mpsc::channel();
        self.sender
            .blocking_send(OwnedWireChunk { bytes, recycle })
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "wire consumer closed"))?;
        recycled.recv().map_err(|_| {
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                "wire consumer closed before completing the socket write",
            )
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Receiver of independently Bao-authenticated RawNarV1 leaves. The final leaf
/// appears only after the decoder has consumed COMPLETE and clean EOF. This is
/// the crate-internal bounded primitive TASK-62 will expose through
/// `peer-fabric::NarStream` and connect to the HTTP body; it is not a daemon API
/// yet. The current `NarTransfer::fetch -> Vec` path is only a collector wrapper
/// around it. Its one-raw-leaf invariant covers transport-owned buffers under
/// pull-based use: a caller can retain clones of returned `Bytes`, and TASK-62
/// must include the real HTTP consumer in its end-to-end memory oracle.
pub(crate) struct VerifiedNarStream {
    leaves: tokio::sync::mpsc::Receiver<VerifiedLeaf>,
    verifier: tokio::task::JoinHandle<io::Result<u64>>,
    expected: Blake3Digest,
    cancel: tokio::sync::mpsc::Sender<BaoWireItem>,
    transport_failure: Arc<std::sync::Mutex<Option<String>>>,
    previous_leaf_release: Option<std::sync::mpsc::Sender<()>>,
    leaves_finished: bool,
}

struct VerifiedLeaf {
    bytes: bytes::Bytes,
    release_on_next_pull: std::sync::mpsc::Sender<()>,
}

impl VerifiedNarStream {
    pub(crate) async fn next_leaf(&mut self) -> Option<bytes::Bytes> {
        // Do not let the verifier allocate the next raw leaf until the caller
        // asks for it. `mpsc` capacity alone is insufficient because a send
        // completes when queued. This is pull discipline, not a Bytes-drop
        // oracle: callers may retain or clone earlier leaves.
        if let Some(release) = self.previous_leaf_release.take() {
            let _ = release.send(());
        }
        match self.leaves.recv().await {
            Some(leaf) => {
                self.previous_leaf_release = Some(leaf.release_on_next_pull);
                Some(leaf.bytes)
            }
            None => {
                self.leaves_finished = true;
                None
            }
        }
    }

    pub(crate) async fn finish(mut self) -> Result<u64, TransferError> {
        if !self.leaves_finished {
            self.leaves.close();
            // Dropping this acknowledgement releases a verifier blocked after
            // handing out the previous leaf. It then fails closed rather than
            // leaking a blocking worker while cancellation is delivered.
            self.previous_leaf_release.take();
            let _ = self
                .cancel
                .send(BaoWireItem::Error(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "verified stream finish called before leaf EOF",
                )))
                .await;
            let _ = self.verifier.await;
            return Err(TransferError::Unavailable(format!(
                "verified stream for {} was finished before all authenticated leaves were pulled",
                self.expected
            )));
        }
        let result = self.verifier.await.map_err(|error| {
            TransferError::Unavailable(format!(
                "Bao verifier worker failed for {}: {error}",
                self.expected
            ))
        })?;
        match result {
            Ok(bytes) => Ok(bytes),
            Err(error) => {
                let transport_failure = match self.transport_failure.lock() {
                    Ok(mut failure) => failure.take(),
                    Err(poisoned) => poisoned.into_inner().take(),
                };
                if let Some(why) = transport_failure {
                    Err(TransferError::Unavailable(why))
                } else {
                    Err(TransferError::AuthenticationFailed {
                        expected: self.expected,
                        reason: error.to_string(),
                    })
                }
            }
        }
    }
}

pub(crate) struct VerifiedNarWireSink {
    sender: tokio::sync::mpsc::Sender<BaoWireItem>,
    transport_failure: Arc<std::sync::Mutex<Option<String>>>,
}

impl VerifiedNarWireSink {
    async fn send(&self, chunk: Vec<u8>) -> Result<(), ()> {
        self.sender
            .send(BaoWireItem::Data(chunk))
            .await
            .map_err(|_| ())
    }

    async fn fail(&self, error: io::Error) {
        let why = error.to_string();
        match self.transport_failure.lock() {
            Ok(mut failure) => *failure = Some(why),
            Err(poisoned) => *poisoned.into_inner() = Some(why),
        }
        let _ = self.sender.send(BaoWireItem::Error(error)).await;
    }

    async fn finish(&self) -> Result<(), ()> {
        self.sender.send(BaoWireItem::End).await.map_err(|_| ())
    }

    async fn closed(&self) {
        self.sender.closed().await;
    }
}

pub(crate) async fn verified_nar_stream(
    content: Blake3Digest,
    raw_size: u64,
    codec: WireCodec,
) -> (VerifiedNarWireSink, VerifiedNarStream) {
    verified_nar_stream_with_pools(content, raw_size, codec, &BAO_WORKER_POOLS).await
}

async fn verified_nar_stream_with_pools(
    content: Blake3Digest,
    raw_size: u64,
    codec: WireCodec,
    pools: &BaoWorkerPools,
) -> (VerifiedNarWireSink, VerifiedNarStream) {
    let permit = pools.acquire_fetch().await;
    let (wire_tx, wire_rx) = tokio::sync::mpsc::channel::<BaoWireItem>(1);
    let (leaf_tx, leaf_rx) = tokio::sync::mpsc::channel::<VerifiedLeaf>(1);
    let transport_failure = Arc::new(std::sync::Mutex::new(None));
    let root = bao_tree::blake3::Hash::from(*content.as_bytes());
    let verifier = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut blocking_reader = BlockingBaoWireReader::new(wire_rx);
        nar_v4::decode_verified(&mut blocking_reader, root, raw_size, codec, |leaf| {
            let (release_on_next_pull, wait_for_next_pull) = std::sync::mpsc::channel();
            leaf_tx
                .blocking_send(VerifiedLeaf {
                    bytes: leaf,
                    release_on_next_pull,
                })
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::BrokenPipe, "verified-leaf consumer closed")
                })?;
            wait_for_next_pull.recv().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "verified-leaf caller stopped before requesting the next leaf",
                )
            })
        })
    });
    (
        VerifiedNarWireSink {
            sender: wire_tx.clone(),
            transport_failure: Arc::clone(&transport_failure),
        },
        VerifiedNarStream {
            leaves: leaf_rx,
            verifier,
            expected: content,
            cancel: wire_tx,
            transport_failure,
            previous_leaf_release: None,
            leaves_finished: false,
        },
    )
}

/// Send a fetch REQUEST on an opened outbound stream: the 32-byte content digest followed by
/// the 1-byte `accept` codec bitmask (which codecs the fetcher can DECODE - raw is mandatory,
/// TASK-99), flushed. Deliberately does NOT close the write half - the open write half is the
/// requester's "still interested" signal the server watches, so closing it early would look
/// like an abandoned request (see [`serve_stream_with_permit`]).
pub(crate) async fn write_request<W>(
    writer: &mut W,
    content: &Blake3Digest,
    accept: u8,
) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    writer.write_all(content.as_bytes()).await?;
    writer.write_all(&[accept]).await?;
    writer.flush().await
}

/// Read and authenticate one `/nar/4` response. The untrusted header declares
/// exact raw geometry before any tree allocation; every full-range Bao leaf is
/// verified against `content` in a bounded worker before it reaches the
/// collector. The final leaf is retained until COMPLETE and clean FIN.
///
/// `NarTransfer` still returns a `Vec` for seam compatibility; TASK-62 removes
/// that final collector. The wire pump, encoded-leaf decoder, verifier, and
/// verified-leaf handoff are each one-item bounded and independent of NAR size.
#[cfg(test)]
pub(crate) async fn read_response_streamed<R>(
    reader: &mut R,
    expected_size: Option<SignedNarSize>,
    body_idle_timeout: Duration,
    content: &Blake3Digest,
) -> Result<Vec<u8>, TransferError>
where
    R: AsyncRead + Unpin,
{
    read_response_streamed_since(
        reader,
        expected_size,
        body_idle_timeout,
        content,
        std::time::Instant::now(),
        peer_fabric::ACCEPT_RAW_AND_ZSTD,
    )
    .await
    .map(|response| response.bytes)
}

pub(crate) struct AuthenticatedNar {
    pub(crate) bytes: Vec<u8>,
    pub(crate) authenticated_first_leaf_ns: u128,
    pub(crate) total_fetch_ns: u128,
    pub(crate) selected_codec: WireCodec,
}

/// The decoded `/nar/4` response header for a NAR body that follows: the chosen codec and
/// the provider-declared uncompressed RawNarV1 size.
pub(crate) struct NarHeader {
    pub(crate) codec: WireCodec,
    pub(crate) raw_size: u64,
}

/// Read and validate the `/nar/4` response status + codec/size header, returning the body
/// geometry when a NAR body follows.
///
/// This is the SINGLE source of truth for every terminal outcome decided BEFORE a body byte
/// is downloaded - `NotHeld`, `Declined`, the risk-6 `TooLarge` abort, a declared size that
/// disagrees with the signed bound, and an unknown status byte - so the collecting reader
/// ([`read_response_streamed_since`]) and the streaming reader (`open_nar_response_stream`)
/// enforce them IDENTICALLY, and a stream is opened only for a genuine, size-agreed NAR body.
/// Bounding the risk-6 abort here (before `verified_nar_stream` spawns a verifier or
/// `pump_bao_wire` pulls one body byte) caps a lying claim's wasted-download DoS to a
/// ~10-byte header read.
///
/// Trust boundary enforced by the type system: `expected_size` carries
/// [`SignedNarSize`], minted only at the trusted-narinfo boundary so an untrusted
/// peer-declared size or compressed `FileSize` cannot be passed as the abort
/// ceiling.
async fn read_nar_header<R>(
    reader: &mut R,
    expected_size: Option<SignedNarSize>,
    body_idle_timeout: Duration,
    content: &Blake3Digest,
    accept: u8,
) -> Result<NarHeader, TransferError>
where
    R: AsyncRead + Unpin,
{
    let mut status = [0u8; 1];
    match tokio::time::timeout(body_idle_timeout, reader.read_exact(&mut status)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            // A drop, not a decline: the provider never sent a status byte. The stream was
            // reset or closed mid-header, which is the transport condition it is — it must
            // never render with the decline name, which is reserved for a real `Declined`
            // status frame read off the wire below.
            return Err(TransferError::Unavailable(format!(
                "stream dropped by the peer during the NAR header phase for {content} \
                 (closed before its status byte): {error}"
            )));
        }
        Err(_elapsed) => {
            return Err(TransferError::Unavailable(format!(
                "NAR stream for {content} stalled before its status byte for {body_idle_timeout:?}"
            )));
        }
    }
    match status[0] {
        STATUS_NOT_HELD => Err(TransferError::NotHeld(*content)),
        STATUS_DECLINED => {
            let mut reason = [0u8; 1];
            // A declined response fails the fetch whatever the reason byte; an unreadable
            // reason is coerced to the generic supply-failure category, never trusted.
            let reason =
                match tokio::time::timeout(body_idle_timeout, reader.read_exact(&mut reason)).await
                {
                    Ok(Ok(())) => DeclineReason::from_wire(reason[0]),
                    _ => DeclineReason::SupplyFailed,
                };
            Err(TransferError::Unavailable(format!(
                "provider declined to serve {content}: {reason}"
            )))
        }
        STATUS_NAR => {
            let mut header = [0u8; 9];
            match tokio::time::timeout(body_idle_timeout, reader.read_exact(&mut header)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    // Same drop-vs-decline rule as the status byte: a mid-header reset/close
                    // is the transport condition it is, never a decline.
                    return Err(TransferError::Unavailable(format!(
                        "stream dropped by the peer during the NAR header phase for {content} \
                         (closed before its codec/size header): {error}"
                    )));
                }
                Err(_elapsed) => {
                    return Err(TransferError::Unavailable(format!(
                        "NAR stream for {content} stalled before its codec/size header for {body_idle_timeout:?}"
                    )));
                }
            }
            parse_nar_status_header(header, expected_size, content, accept)
        }
        other => Err(TransferError::Unavailable(format!(
            "unknown NAR response status byte {other} from the provider for {content}"
        ))),
    }
}

/// Validate the 9-byte `/nar/4` `STATUS_NAR` header (`codec: u8 || raw_size: u64 LE`)
/// against the request accept mask and the signed size bound.
fn parse_nar_status_header(
    header: [u8; 9],
    expected_size: Option<SignedNarSize>,
    content: &Blake3Digest,
    accept: u8,
) -> Result<NarHeader, TransferError> {
    let codec = WireCodec::from_wire(header[0]).ok_or_else(|| {
        TransferError::Unavailable(format!(
            "provider chose unknown NAR codec byte {} for {content}",
            header[0]
        ))
    })?;
    let codec_bit = match codec {
        WireCodec::Raw => peer_fabric::ACCEPT_RAW,
        WireCodec::Zstd => peer_fabric::ACCEPT_ZSTD,
        WireCodec::Lz4 => peer_fabric::ACCEPT_LZ4,
    };
    if accept & codec_bit == 0 {
        return Err(TransferError::Unavailable(format!(
            "provider selected {codec:?} for {content}, but request accept mask {accept:#04x} did not offer it"
        )));
    }
    let raw_size = u64::from_le_bytes(header[1..].try_into().expect("8-byte size"));
    let cap = expected_size.map_or(MAX_NAR_RESPONSE_BYTES, |size| size.get());
    if raw_size > cap {
        return Err(TransferError::TooLarge {
            limit: cap,
            streamed: raw_size,
        });
    }
    if let Some(expected) = expected_size
        && raw_size != expected.get()
    {
        return Err(TransferError::Unavailable(format!(
            "provider declared raw_size {raw_size} for {content}, signed NarSize is {expected}"
        )));
    }
    Ok(NarHeader { codec, raw_size })
}

#[cfg(feature = "fuzzing")]
pub(crate) fn parse_nar_header_bytes(
    bytes: &[u8],
    expected_size: Option<SignedNarSize>,
    accept: u8,
) -> Result<(WireCodec, u64, usize), TransferError> {
    let content = Blake3Digest::from_bytes([0u8; peer_fabric::BLAKE3_DIGEST_LEN]);
    let (&status, rest) = bytes
        .split_first()
        .ok_or_else(|| TransferError::Unavailable("empty NAR header".to_string()))?;
    match status {
        STATUS_NOT_HELD => Err(TransferError::NotHeld(content)),
        STATUS_DECLINED => {
            let reason = rest
                .first()
                .map(|&b| DeclineReason::from_wire(b))
                .unwrap_or(DeclineReason::SupplyFailed);
            Err(TransferError::Unavailable(format!(
                "provider declined to serve {content}: {reason}"
            )))
        }
        STATUS_NAR => {
            if rest.len() < 9 {
                return Err(TransferError::Unavailable(
                    "truncated NAR codec/size header".to_string(),
                ));
            }
            let header: [u8; 9] = rest[..9].try_into().expect("9 bytes");
            let parsed = parse_nar_status_header(header, expected_size, &content, accept)?;
            Ok((parsed.codec, parsed.raw_size, 10))
        }
        other => Err(TransferError::Unavailable(format!(
            "unknown NAR response status byte {other}"
        ))),
    }
}

/// The out-channel depth for the streaming fetch->HTTP handoff. With 64-KiB Bao leaves the
/// resident in-flight bytes peak at (this depth + the one leaf being sent) leaves, so a depth
/// of 3 bounds the fetcher-side in-flight window to `4 * STREAM_CHUNK_BYTES` =
/// [`peer_fabric::MAX_INFLIGHT_FETCH_BYTES_RAM`] (AC#2/AC#7), NarSize-INDEPENDENT.
const FETCH_OUT_CHANNEL_DEPTH: usize = 3;

/// A bounded, verifier-authenticated, metered stream of raw NAR leaves for the store-and-
/// forward HTTP path (TASK-62 AC#6).
///
/// TASK-62 inc3: promoted from the inc1 `#[cfg(test)]` design validation to the SHIPPED
/// serve path. It backs the libp2p [`peer_fabric::NarTransfer::fetch_stream`] override via
/// [`peer_fabric::NarChunkSource`], so `PeerFabricNarSource` builds the HTTP body from it
/// incrementally (AC#6/AC#4). It is still exercised by the AC#1/#3/#7 mechanism oracles
/// below over synthetic `/nar/4` wire, now against the SAME code the shipped path runs.
///
/// The header phase (status/codec/size + the risk-6 abort) is enforced by [`read_nar_header`]
/// BEFORE this value exists, so its construction implies a genuine, size-agreed NAR body
/// follows. Each [`next_chunk`](Self::next_chunk) yields the NEXT Bao-authenticated leaf; a
/// mid-stream failure (transport reset, stall, or a final Bao authentication failure at EOF)
/// surfaces as a TERMINAL `Err` chunk AFTER the earlier verified leaves - never as wrong bytes
/// (gate 1 holds per leaf; gate 2 sha256==NarHash is Nix's, downstream). Clean completion
/// yields `None`.
pub(crate) struct MeteredNarStream {
    /// The provider-declared uncompressed RawNarV1 size (the Content-Length source on the
    /// correlated path in inc2; the daemon frames chunked on the cold-start `None` path).
    pub(crate) declared_size: u64,
    out: tokio::sync::mpsc::Receiver<Result<MeteredLeaf, io::Error>>,
    driver: Option<tokio::task::JoinHandle<()>>,
    finished: bool,
}

/// One CHARGED verified leaf in flight through the bounded fetch->HTTP handoff.
///
/// The leaf's meter charge is OWNED by this guard from the instant the producer charges it
/// (the leaf ENTERS the in-flight window) until the consumer DEQUEUES it: [`Drop`] releases
/// the charge unless the guard was disarmed at dequeue ([`MeteredLeaf::dequeue`]). So every
/// path that destroys the stream or the handoff releases each still-charged leaf exactly
/// once - a consumer hang-up dropping the receiver (HEAD / downstream disconnect /
/// cancellation) reclaims the queued leaves and their guards fire; an ABORTED driver future
/// is dropped at its await point and the guard on the leaf it holds parked in `send` fires
/// there. Without the guard the aborted task would simply vanish with its charge, and
/// `meter.current()` would never return to zero after a teardown - the leak that kept the
/// in-flight budget occupied after consumers hung up.
struct MeteredLeaf {
    bytes: bytes::Bytes,
    meter: Arc<InflightMeter>,
    charged: u64,
    armed: bool,
}

impl MeteredLeaf {
    /// Charge `bytes.len()` to `meter` and arm the guard - the leaf ENTERS the in-flight
    /// window. This is the ONLY place a charge is created. The caller then hands the value
    /// to the bounded channel (the charge rides queued until dequeue) or lets it drop (send
    /// failure or driver abort - the guard releases it).
    fn new(bytes: bytes::Bytes, meter: Arc<InflightMeter>) -> Self {
        let charged = bytes.len() as u64;
        meter.charge(charged);
        Self {
            bytes,
            meter,
            charged,
            armed: true,
        }
    }

    /// Dequeue: DISARM the guard and release the charge - the leaf LEAVES the in-flight
    /// window - then hand the verified bytes out. Exactly one of this release and the
    /// `Drop` release runs per charge, never both.
    fn dequeue(mut self) -> bytes::Bytes {
        self.armed = false;
        self.meter.release(self.charged);
        std::mem::take(&mut self.bytes)
    }
}

impl Drop for MeteredLeaf {
    fn drop(&mut self) {
        // Teardown release: the leaf was charged but never dequeued (the channel was dropped
        // under it, or the aborted driver was dropped holding it). Reclaiming the memory is
        // not enough - the meter charge must go too, or `current()` lies after teardown.
        if self.armed {
            self.meter.release(self.charged);
        }
    }
}

impl MeteredNarStream {
    /// Pull the next Bao-authenticated raw NAR leaf. `Some(Ok(bytes))` is a verified chunk;
    /// `Some(Err(_))` is the TERMINAL mid-stream failure (the client sees a truncated NAR and
    /// Nix retries the next substituter - the PRD additive invariant, AC#3); `None` is clean EOF.
    /// The meter is released HERE, at DEQUEUE (when this leaf leaves the bounded handoff) - NOT
    /// when the HTTP client has consumed the bytes. So `meter.current()` reaches 0 after a clean
    /// drain AND after teardown: a leaf that is never dequeued is released by its own
    /// [`MeteredLeaf`] guard when the stream (or the aborted driver) is destroyed.
    pub(crate) async fn next_chunk(&mut self) -> Option<Result<bytes::Bytes, io::Error>> {
        if self.finished {
            return None;
        }
        match self.out.recv().await {
            Some(Ok(leaf)) => Some(Ok(leaf.dequeue())),
            Some(Err(error)) => {
                self.finished = true;
                Some(Err(error))
            }
            None => {
                self.finished = true;
                None
            }
        }
    }
}

/// The [`peer_fabric::NarChunkSource`] view the shipped serve path consumes: it forwards to the
/// inherent [`MeteredNarStream::next_chunk`] (which releases the DEQUEUED leaf from the meter).
/// The trait is what lets `peer_source` build one HTTP body regardless of which backend produced
/// the stream.
#[async_trait::async_trait]
impl NarChunkSource for MeteredNarStream {
    async fn next_chunk(&mut self) -> Option<Result<bytes::Bytes, io::Error>> {
        MeteredNarStream::next_chunk(self).await
    }
}

impl Drop for MeteredNarStream {
    fn drop(&mut self) {
        // Teardown: dropping the consumer aborts the producer task, so a client disconnect / HEAD
        // / cancellation stops the peer transfer promptly (task-cancellation latency) rather than
        // waiting for the next leaf boundary. This ABORTS - it does NOT drain. The queued leaves
        // are reclaimed by dropping the channel, and each queued leaf's [`MeteredLeaf`] guard
        // RELEASES its charge on that drop, so `meter.current()` returns to 0 on teardown as well
        // as after a clean drain; the one leaf the driver may hold parked in `send` is released
        // by its own guard when the aborted driver future is dropped.
        if let Some(driver) = self.driver.take() {
            driver.abort();
        }
    }
}

/// Open a bounded, metered streaming read of the `/nar/4` response for the store-and-forward
/// HTTP path (TASK-62 AC#6). Enforces the header/size gates synchronously via
/// [`read_nar_header`] - so `NotHeld` / `Declined` / the risk-6 `TooLarge` abort / a size
/// mismatch are returned as `Err` BEFORE any body byte, hence before a 200 could be committed
/// to the client - then spawns a producer that pumps the wire, verifies each leaf against
/// `content` (gate 1), COPIES it into an independently-owned `Bytes`, charges the shared
/// `meter` by wrapping it in a [`MeteredLeaf`] guard, and forwards it into a depth-bounded
/// channel. The channel depth bounds resident fetch-side bytes to
/// [`peer_fabric::MAX_INFLIGHT_FETCH_BYTES_RAM`] independent of NAR size, and the per-leaf
/// guard guarantees the charge is released on every teardown path (see `MeteredLeaf`).
///
/// The per-leaf copy is deliberate and NOT extra O(N) work versus the collector: the old
/// collector already copied every leaf via `extend_from_slice`. Copying decouples the
/// consumer-held `Bytes` from the verifier's pull-discipline buffer, so retaining a delivered
/// chunk past the next pull is memory-safe.
///
/// `reader` is taken BY VALUE (`Send + 'static`) because the producer owns it for the transfer;
/// the libp2p substream is exactly such an owned handle.
pub(crate) async fn open_nar_response_stream<R>(
    mut reader: R,
    expected_size: Option<SignedNarSize>,
    body_idle_timeout: Duration,
    content: Blake3Digest,
    accept: u8,
    meter: Arc<InflightMeter>,
    transfer_deadline: tokio::time::Instant,
) -> Result<MeteredNarStream, TransferError>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let NarHeader { codec, raw_size } = read_nar_header(
        &mut reader,
        expected_size,
        body_idle_timeout,
        &content,
        accept,
    )
    .await?;

    let (wire_sink, mut verified) = verified_nar_stream(content, raw_size, codec).await;
    let (out_tx, out_rx) =
        tokio::sync::mpsc::channel::<Result<MeteredLeaf, io::Error>>(FETCH_OUT_CHANNEL_DEPTH);
    let producer_meter = Arc::clone(&meter);
    let driver = tokio::spawn(async move {
        // A CLONE of the out-sender kept OUTSIDE the deadline-bounded `work`, so the driver can
        // still surface a terminal Err after `work` (which owns `out_tx`) is dropped on expiry.
        let deadline_tx = out_tx.clone();
        let work = async move {
            // Pump the wire into the verifier and forward verified leaves concurrently (the same
            // join the collector uses). The forward loop hands each verified leaf to the
            // bounded handoff as a [`MeteredLeaf`] guard, which charges the meter as the leaf
            // enters and releases it at dequeue - or on ANY teardown path (consumer drop,
            // driver abort), so the charge can never outlive the bytes. The instant the
            // consumer is gone (send error), the un-handed leaf's own guard releases it and
            // the loop stops; halting here also aborts the peer transfer promptly.
            let pump = pump_bao_wire(&mut reader, wire_sink, body_idle_timeout, &content);
            let forward = async {
                while let Some(leaf) = verified.next_leaf().await {
                    let charged = MeteredLeaf::new(
                        bytes::Bytes::copy_from_slice(&leaf),
                        Arc::clone(&producer_meter),
                    );
                    if out_tx.send(Ok(charged)).await.is_err() {
                        // Consumer dropped: the `MeteredLeaf` guard releases the leaf we charged
                        // but could not hand off. Dropping `verified` and the pump future
                        // aborts the peer transfer.
                        return false; // did not complete cleanly
                    }
                }
                true
            };
            let (pump_result, forwarded_all) = tokio::join!(pump, forward);
            if !forwarded_all {
                return; // consumer went away mid-stream; nothing more to deliver
            }
            // All leaves forwarded. Confirm the verifier's terminal contract (COMPLETE + clean
            // FIN + full authentication). A failure HERE - after leaves were delivered - becomes a
            // TERMINAL error chunk so the HTTP body errors out and Nix refetches (AC#3), never a
            // clean EOF that would present a truncated NAR as complete.
            let terminal = match (verified.finish().await, pump_result) {
                (Ok(verified_bytes), Ok(())) if verified_bytes == raw_size => None,
                (Ok(verified_bytes), Ok(())) => Some(format!(
                    "Bao verifier completed {verified_bytes} B, header declared {raw_size} B for {content}"
                )),
                (Err(error), _) => Some(error.to_string()),
                (_, Err(error)) => Some(error.to_string()),
            };
            if let Some(why) = terminal {
                let _ = out_tx
                    .send(Err(io::Error::new(io::ErrorKind::InvalidData, why)))
                    .await;
            }
            // Dropping out_tx closes the channel: the consumer sees clean EOF (None) on success or
            // the terminal Err above on failure.
        };
        // ABSOLUTE TRANSFER DEADLINE (TASK-62 HIGH-1). The streaming body is bounded by the SAME
        // absolute envelope the collecting `fetch` enforced over the WHOLE operation - not just
        // the RENEWABLE `body_idle_timeout`. Without it a hostile peer dribbling one byte just
        // under the idle timeout holds Nix's committed response open past the total bound, or
        // (under consumer backpressure) pins a Bao worker indefinitely. On expiry we surface a
        // TERMINAL `Err` (so the HTTP body errors and Nix refetches upstream - absent-or-correct)
        // and DROP `work`, which drops `reader`/`wire_sink`/`verified`, aborting the pump and
        // releasing the Bao verifier worker. NOTE: this bounds peer AND consumer time together
        // (streaming couples them); a legitimately slow consumer on a very large NAR is aborted
        // at the deadline and Nix refetches - safe, and the same absolute envelope buffering used.
        if tokio::time::timeout_at(transfer_deadline, work)
            .await
            .is_err()
        {
            let _ = deadline_tx
                .send(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("NAR transfer for {content} exceeded its absolute transfer deadline"),
                )))
                .await;
        }
    });

    Ok(MeteredNarStream {
        declared_size: raw_size,
        out: out_rx,
        driver: Some(driver),
        finished: false,
    })
}

pub(crate) async fn read_response_streamed_since<R>(
    reader: &mut R,
    expected_size: Option<SignedNarSize>,
    body_idle_timeout: Duration,
    content: &Blake3Digest,
    request_started: std::time::Instant,
    accept: u8,
) -> Result<AuthenticatedNar, TransferError>
where
    R: AsyncRead + Unpin,
{
    let NarHeader { codec, raw_size } =
        match read_nar_header(reader, expected_size, body_idle_timeout, content, accept).await {
            Ok(header) => header,
            Err(error) => return Err(error),
        };

    let (wire_sink, mut verified) = verified_nar_stream(*content, raw_size, codec).await;

    let pump = pump_bao_wire(reader, wire_sink, body_idle_timeout, content);
    let collect = async {
        let mut raw = Vec::new();
        let mut first_leaf = None;
        while let Some(leaf) = verified.next_leaf().await {
            first_leaf.get_or_insert_with(std::time::Instant::now);
            raw.extend_from_slice(&leaf);
        }
        (raw, first_leaf)
    };
    let (pump_result, (raw, first_leaf)) = tokio::join!(pump, collect);
    let verified_bytes = verified.finish().await?;
    pump_result?;
    if verified_bytes != raw_size || raw.len() as u64 != raw_size {
        return Err(TransferError::Unavailable(format!(
            "Bao verifier completed {verified_bytes} B and collector got {} B, header declared {raw_size} B",
            raw.len()
        )));
    }
    let authenticated_first_leaf_ns = first_leaf
        .map(|first_leaf| first_leaf.duration_since(request_started).as_nanos())
        .ok_or_else(|| {
            TransferError::Unavailable(format!(
                "successful Bao verification for {content} emitted no authenticated leaf"
            ))
        })?;
    tracing::debug!(
        %content,
        authenticated_first_leaf_ns,
        raw_size,
        "libp2p fetch: first Bao-authenticated leaf exposed"
    );
    Ok(AuthenticatedNar {
        bytes: raw,
        authenticated_first_leaf_ns,
        total_fetch_ns: request_started.elapsed().as_nanos(),
        selected_codec: codec,
    })
}

pub(crate) async fn pump_bao_wire<R>(
    reader: &mut R,
    sender: VerifiedNarWireSink,
    body_idle_timeout: Duration,
    content: &Blake3Digest,
) -> Result<(), TransferError>
where
    R: AsyncRead + Unpin,
{
    let mut buf = vec![0u8; NAR_STREAM_CHUNK];
    loop {
        let read = tokio::select! {
            () = sender.closed() => {
                return Err(TransferError::Unavailable(format!(
                    "Bao verifier stopped before the wire ended for {content}"
                )));
            }
            read = tokio::time::timeout(body_idle_timeout, reader.read(&mut buf)) => read,
        };
        let n = match read {
            Ok(Ok(0)) => {
                sender.finish().await.map_err(|()| {
                    TransferError::Unavailable(format!(
                        "Bao verifier stopped before transport EOF for {content}"
                    ))
                })?;
                break;
            }
            Ok(Ok(n)) => n,
            Ok(Err(error)) => {
                sender
                    .fail(io::Error::new(error.kind(), error.to_string()))
                    .await;
                return Err(TransferError::Unavailable(format!(
                    "NAR stream for {content} failed mid-transfer: {error}"
                )));
            }
            Err(_elapsed) => {
                let why = format!(
                    "NAR transfer for {content} stalled: no bytes for {body_idle_timeout:?}"
                );
                sender
                    .fail(io::Error::new(io::ErrorKind::TimedOut, why.clone()))
                    .await;
                return Err(TransferError::Unavailable(format!(
                    "NAR transfer for {content} stalled: no bytes for {body_idle_timeout:?}"
                )));
            }
        };
        if sender.send(buf[..n].to_vec()).await.is_err() {
            return Err(TransferError::Unavailable(format!(
                "Bao verifier stopped before the wire ended for {content}"
            )));
        }
    }
    Ok(())
}

/// Frame a response and close its write half. A NAR uses the wholesale v4
/// header (`status`, response-global codec, exact raw size), canonical Bao
/// preorder body, COMPLETE marker, then FIN.
async fn write_response<W>(
    writer: &mut W,
    response: NarResponse,
    codec: WireCodec,
    level: i32,
    content: &Blake3Digest,
) -> Result<(), ResponseWriteError>
where
    W: AsyncWrite + Unpin,
{
    match response {
        NarResponse::NotHeld => writer
            .write_all(&[STATUS_NOT_HELD])
            .await
            .map_err(ResponseWriteError::Transport)?,
        NarResponse::Declined(reason) => writer
            .write_all(&[STATUS_DECLINED, reason.wire()])
            .await
            .map_err(ResponseWriteError::Transport)?,
        NarResponse::Nar(bytes) => {
            write_memory_nar_v4(writer, bytes, codec, level, content).await?;
        }
    }
    writer
        .flush()
        .await
        .map_err(ResponseWriteError::Transport)?;
    // Half-close: the FIN is how the fetcher knows the (length-prefix-free) NAR is complete.
    writer.close().await.map_err(ResponseWriteError::Transport)
}

async fn write_memory_nar_v4<W>(
    writer: &mut W,
    bytes: Arc<Vec<u8>>,
    codec: WireCodec,
    level: i32,
    content: &Blake3Digest,
) -> Result<(), ResponseWriteError>
where
    W: AsyncWrite + Unpin,
{
    let proof_started = std::time::Instant::now();
    let permit = BAO_WORKER_POOLS.acquire_serve().await;
    let prepared = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let raw_size = bytes.len() as u64;
        let mut cursor = io::Cursor::new(bytes.as_slice());
        let outboard = nar_v4::create_outboard(&mut cursor, raw_size)?;
        Ok::<_, io::Error>((bytes, outboard))
    })
    .await
    .map_err(|error| ResponseWriteError::Supply(format!("Bao proof worker failed: {error}")))?
    .map_err(|error| ResponseWriteError::Supply(format!("Bao proof creation failed: {error}")))?;
    let (bytes, outboard) = prepared;
    let requested_root = bao_tree::blake3::Hash::from(*content.as_bytes());
    if outboard.root != requested_root {
        return Err(ResponseWriteError::Supply(format!(
            "memory source root {} does not match requested {content}",
            outboard.root.to_hex()
        )));
    }
    let proof_preparation_ns = proof_started.elapsed().as_nanos();
    let encode_started = std::time::Instant::now();
    let raw_size = bytes.len() as u64;
    writer
        .write_all(&[&[STATUS_NAR, codec.wire()][..], &raw_size.to_le_bytes()].concat())
        .await
        .map_err(ResponseWriteError::Transport)?;

    let (wire_tx, mut wire_rx) = tokio::sync::mpsc::channel::<OwnedWireChunk>(1);
    let permit = BAO_WORKER_POOLS.acquire_serve().await;
    let encoder = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let (sink, raw_bytes, framed_bao_bytes) = nar_v4::encode_validated(
            bytes.as_slice(),
            &outboard,
            BlockingChunkWriter::new(wire_tx),
            codec,
            level,
        )?;
        drop(sink);
        Ok::<_, io::Error>((raw_bytes, framed_bao_bytes))
    });
    let mut write_error = None;
    while let Some(item) = wire_rx.recv().await {
        let OwnedWireChunk { mut bytes, recycle } = item;
        if let Err(error) = writer.write_all(&bytes).await {
            write_error = Some(error);
            wire_rx.close();
            drop(recycle);
            break;
        }
        bytes.clear();
        let _ = recycle.send(bytes);
    }
    let encoded = encoder.await.map_err(|error| {
        ResponseWriteError::Supply(format!("Bao encode worker failed: {error}"))
    })?;
    if let Some(error) = write_error {
        return Err(ResponseWriteError::Transport(error));
    }
    let (pass2_bytes, framed_bao_bytes) = encoded.map_err(|error| {
        ResponseWriteError::Supply(format!("Bao authentication/framing failed: {error}"))
    })?;
    if pass2_bytes != raw_size {
        return Err(ResponseWriteError::Supply(format!(
            "Bao pass encoded {pass2_bytes} B, expected {raw_size} B"
        )));
    }
    writer
        .write_all(nar_v4::COMPLETE_MARKER)
        .await
        .map_err(ResponseWriteError::Transport)?;
    let wire =
        nar_v4::NarV4WireAccounting::from_framed_bao_bytes(raw_size, codec, framed_bao_bytes)
            .map_err(|error| {
                ResponseWriteError::Supply(format!("/nar/4 byte accounting failed: {error}"))
            })?;
    let encode_transfer_ns = encode_started.elapsed().as_nanos();
    let pass1_ms = u64::try_from(proof_preparation_ns / 1_000_000).unwrap_or(u64::MAX);
    let encode_transfer_ms = u64::try_from(encode_transfer_ns / 1_000_000).unwrap_or(u64::MAX);
    tracing::debug!(
        %content,
        single_pass = true,
        pass1_ms,
        encode_transfer_ms,
        proof_preparation_ns,
        encode_transfer_ns,
        pass1_bytes = raw_size,
        pass2_bytes,
        proof_bytes = wire.proof_bytes,
        leaf_count = wire.leaf_count,
        leaf_length_prefix_bytes = wire.leaf_length_prefix_bytes,
        encoded_leaf_bytes = wire.encoded_leaf_bytes,
        response_protocol_bytes = wire.response_protocol_bytes,
        exchange_protocol_bytes = wire.exchange_protocol_bytes,
        memory_proof_and_encode_ns = proof_started.elapsed().as_nanos(),
        "libp2p serve: memory Bao response completed"
    );
    Ok(())
}

fn validate_replay_completion(
    source: &ReplayableProcessSource,
    pass: &'static str,
    completion: SupervisedProcessCompletion,
) -> Result<u64, String> {
    if completion.stdout_exceeded_limit {
        return Err(format!(
            "{pass} source {} exceeded declared raw_size {} B",
            source.program.display(),
            source.declared_size
        ));
    }
    if completion.stdout_bytes_read as u64 != source.declared_size {
        return Err(format!(
            "{pass} source {} produced {} B, declared raw_size is {} B",
            source.program.display(),
            completion.stdout_bytes_read,
            source.declared_size
        ));
    }
    if !completion.status.success() {
        return Err(format!(
            "{pass} source process {} exited {} after {} B: {}",
            source.program.display(),
            completion.status,
            completion.stdout_bytes_read,
            String::from_utf8_lossy(&completion.stderr).trim()
        ));
    }
    Ok(completion.stdout_bytes_read as u64)
}

async fn pump_process_stdout(
    mut process: SupervisedProcessStream,
    sender: tokio::sync::mpsc::Sender<io::Result<Vec<u8>>>,
    source: &ReplayableProcessSource,
    pass: &'static str,
) -> Result<u64, String> {
    while let Some(chunk) = process.next_chunk().await {
        if sender.send(Ok(chunk)).await.is_err() {
            let _ = process.cancel_and_wait().await;
            return Err(format!(
                "{pass} Bao worker stopped before source {} completed",
                source.program.display()
            ));
        }
    }
    drop(sender);
    let completion = process.finish().await.map_err(|error| {
        format!(
            "waiting for {pass} source process {}: {error}",
            source.program.display()
        )
    })?;
    validate_replay_completion(source, pass, completion)
}

#[derive(Clone, Copy)]
struct ProcessServeContext<'a> {
    source: &'a ReplayableProcessSource,
    supervisor: &'a TaskSupervisorHandle,
    cleanup: &'a ServeProcessCleanup,
    pools: &'a BaoWorkerPools,
    inline_buffer_max: Option<u64>,
    proof_dir: Option<&'a crate::proof_cache::LockedDir>,
}

struct StartedReplay {
    process: SupervisedProcessStream,
    first: Vec<u8>,
    permit: tokio::sync::OwnedSemaphorePermit,
}

struct PreparedProcessOutboard {
    replay: Option<StartedReplay>,
    outboard: bao_tree::io::outboard::PreOrderOutboard<Vec<u8>>,
    pass1_bytes: u64,
    proof_preparation_ns: u128,
    buffered_body: Option<Vec<u8>>,
}

async fn prepare_process_outboard(
    context: ProcessServeContext<'_>,
    content: &Blake3Digest,
    charge_gate: Option<PreSpawnGate>,
    declined: &Arc<AtomicBool>,
) -> Result<PreparedProcessOutboard, PrepareError> {
    let started = std::time::Instant::now();
    // TASK-297 HIGH-2 + HIGH-A (charge ATOMIC with the spawn): a Bao permit is held and codec
    // negotiation has succeeded, so the regenerate is ABOUT TO RUN. The per-authenticated-PeerId
    // amplification charge is NOT taken here in the async task - doing so raced the real spawn, which
    // `source.start` only QUEUES (the supervisor spawns `nix-store --dump` later, after a cancel
    // check), so a timed half-close could cancel BEFORE the spawn yet AFTER the charge, filling the
    // global window with zero work. Instead the charge rides `charge_gate` down into the supervisor,
    // which runs it under the launch mutex AFTER the cancel-before-spawn check and BEFORE
    // `Command::spawn`: a cancel-before-spawn never charges, an over-cap decline provably prevents the
    // spawn (surfaced via `declined`), and an admitted charge is observed iff the OS process is
    // created. It is NEVER refunded: a half-close/timeout/error at ANY later point (including the
    // 32 KiB in-child-buffer window before any byte reaches the pipe) leaves it charged, because the
    // peer already caused the spawn.
    let permit = context.pools.acquire_serve().await;
    let raw_size = context.source.declared_size;
    let capture_limit = context
        .inline_buffer_max
        .filter(|&max| raw_size <= max)
        .and_then(|_| usize::try_from(raw_size).ok());
    let requested = bao_tree::blake3::Hash::from(*content.as_bytes());
    let slot = context
        .proof_dir
        .filter(|_| capture_limit.is_none() && raw_size > 65536)
        .map(|(dir, lock)| (crate::proof_cache::slot(dir, requested), lock.clone()));
    let mut process = context
        .source
        .start(context.supervisor, context.cleanup, "pass1", charge_gate)
        .map_err(PrepareError::Supply)?;
    let (data_tx, data_rx) = tokio::sync::mpsc::channel::<io::Result<Vec<u8>>>(1);
    // Defer all cache I/O and proof verification until the supervisor admits
    // the first dump. Keep the conservative two-dump reservation on a hit.
    let permit = if let Some((path, lock)) = slot.clone() {
        let Some(first) = process.next_chunk().await else {
            let _ = process.finish().await;
            if declined.load(Ordering::Acquire) {
                return Err(PrepareError::Declined);
            }
            return Err(PrepareError::Supply(
                "proof source produced no bytes".into(),
            ));
        };
        let (permit, cached) = tokio::task::spawn_blocking(move || {
            let _lock = lock;
            (permit, crate::proof_cache::load(&path, requested, raw_size))
        })
        .await
        .map_err(|e| PrepareError::Supply(e.to_string()))?;
        if let Some(outboard) = cached {
            return Ok(PreparedProcessOutboard {
                replay: Some(StartedReplay {
                    process,
                    first,
                    permit,
                }),
                outboard,
                pass1_bytes: 0,
                proof_preparation_ns: started.elapsed().as_nanos(),
                buffered_body: None,
            });
        }
        data_tx
            .try_send(Ok(first))
            .map_err(|e| PrepareError::Supply(e.to_string()))?;
        permit
    } else {
        permit
    };
    let worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let reader = BlockingChunkReader::new(data_rx);
        if let Some(limit) = capture_limit {
            let mut tee = BoundedCaptureReader::new(reader, limit);
            let outboard = nar_v4::create_outboard(&mut tee, raw_size)?;
            Ok::<_, io::Error>((outboard, Some(tee.into_captured())))
        } else {
            let mut reader = reader;
            let outboard = nar_v4::create_outboard(&mut reader, raw_size)?;
            Ok::<_, io::Error>((outboard, None))
        }
    });
    let (process_result, outboard_result) = tokio::join!(
        pump_process_stdout(process, data_tx, context.source, "pass1"),
        worker
    );
    // An over-cap DECLINE aborts the spawn inside the supervisor, so `process_result`/`outboard_result`
    // here only reflect the empty, never-spawned stream. Attribute it to the amplification cap FIRST -
    // BEFORE interpreting those (necessarily failed) results as a supply error.
    if declined.load(Ordering::Acquire) {
        return Err(PrepareError::Declined);
    }
    let pass1_bytes = process_result.map_err(PrepareError::Supply)?;
    let (outboard, buffered_body) = outboard_result
        .map_err(|error| PrepareError::Supply(format!("pass1 Bao proof worker failed: {error}")))?
        .map_err(|error| {
            PrepareError::Supply(format!("pass1 Bao proof creation failed: {error}"))
        })?;
    if let Some(buf) = &buffered_body
        && buf.len() as u64 != raw_size
    {
        return Err(PrepareError::Supply(format!(
            "pass1 buffered byte-accounting mismatch: captured {} B, declared {raw_size} B",
            buf.len()
        )));
    }
    if outboard.root != requested {
        return Err(PrepareError::Supply(format!(
            "pass1 source {} for {content} has root {}, refusing before STATUS_NAR",
            context.source.program.display(),
            outboard.root.to_hex()
        )));
    }
    let outboard = if let Some((path, lock)) = slot {
        let permit = context.pools.acquire_serve().await;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _lock = lock;
            if let Err(error) = crate::proof_cache::store(&path, &outboard) {
                tracing::debug!(%error, "could not cache Bao proof");
            }
            outboard
        })
        .await
        .map_err(|e| PrepareError::Supply(e.to_string()))?
    } else {
        outboard
    };
    Ok(PreparedProcessOutboard {
        replay: None,
        outboard,
        pass1_bytes,
        proof_preparation_ns: started.elapsed().as_nanos(),
        buffered_body,
    })
}

async fn drain_nar_v4_wire<W>(
    writer: &mut W,
    mut wire_rx: tokio::sync::mpsc::Receiver<OwnedWireChunk>,
) -> Result<(), ProcessServeError>
where
    W: AsyncWrite + Unpin,
{
    while let Some(item) = wire_rx.recv().await {
        let OwnedWireChunk { mut bytes, recycle } = item;
        if let Err(error) = writer.write_all(&bytes).await {
            // This future owns `wire_rx`; returning without closing it would
            // leave the receiver open until the surrounding join completed.
            // Closing it and dropping this ownership acknowledgement makes
            // both the encoder and any process-input pump unwind promptly.
            wire_rx.close();
            drop(recycle);
            return Err(ProcessServeError::Transport(format!(
                "writing authenticated pass2 bytes: {error}"
            )));
        }
        bytes.clear();
        let _ = recycle.send(bytes);
    }
    Ok(())
}

async fn write_buffered_nar_v4<W>(
    writer: &mut W,
    declared_size: u64,
    pools: &BaoWorkerPools,
    outboard: bao_tree::io::outboard::PreOrderOutboard<Vec<u8>>,
    buffered_body: Vec<u8>,
    codec: WireCodec,
    level: i32,
) -> Result<(u64, nar_v4::NarV4WireAccounting), ProcessServeError>
where
    W: AsyncWrite + Unpin,
{
    let permit = pools.acquire_serve().await;
    let (wire_tx, wire_rx) = tokio::sync::mpsc::channel::<OwnedWireChunk>(1);
    let encoder = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut reader = io::Cursor::new(buffered_body);
        let (sink, raw_bytes, framed_bao_bytes) = nar_v4::encode_validated_reader(
            &mut reader,
            &outboard,
            BlockingChunkWriter::new(wire_tx),
            codec,
            level,
        )?;
        drop(sink);
        Ok::<_, io::Error>((raw_bytes, framed_bao_bytes))
    });
    let (wire_result, encode_result) = tokio::join!(drain_nar_v4_wire(writer, wire_rx), encoder);
    wire_result?;
    let (encoded_raw_bytes, framed_bao_bytes) = encode_result
        .map_err(|error| {
            ProcessServeError::Supply(format!("pass2 Bao encoder worker failed: {error}"))
        })?
        .map_err(|error| {
            ProcessServeError::Supply(format!("pass2 Bao authentication/framing failed: {error}"))
        })?;
    if encoded_raw_bytes != declared_size {
        return Err(ProcessServeError::Supply(format!(
            "pass2 byte-accounting mismatch: Bao {encoded_raw_bytes} B, declared {declared_size} B"
        )));
    }
    let wire =
        nar_v4::NarV4WireAccounting::from_framed_bao_bytes(declared_size, codec, framed_bao_bytes)
            .map_err(|error| {
                ProcessServeError::Supply(format!("pass2 /nar/4 byte accounting failed: {error}"))
            })?;
    Ok((encoded_raw_bytes, wire))
}

async fn write_process_nar_v4<W>(
    writer: &mut W,
    context: ProcessServeContext<'_>,
    outboard: bao_tree::io::outboard::PreOrderOutboard<Vec<u8>>,
    replay: Option<StartedReplay>,
    codec: WireCodec,
    level: i32,
) -> Result<(u64, nar_v4::NarV4WireAccounting), ProcessServeError>
where
    W: AsyncWrite + Unpin,
{
    let (data_tx, data_rx) = tokio::sync::mpsc::channel::<io::Result<Vec<u8>>>(1);
    let (permit, process) = if let Some(StartedReplay {
        process,
        first,
        permit,
    }) = replay
    {
        data_tx
            .try_send(Ok(first))
            .map_err(|e| ProcessServeError::Supply(e.to_string()))?;
        (permit, process)
    } else {
        let permit = context.pools.acquire_serve().await;
        // The uncached first dump already charged the peer.
        let process = context
            .source
            .start(context.supervisor, context.cleanup, "pass2", None)
            .map_err(ProcessServeError::Supply)?;
        (permit, process)
    };
    let (wire_tx, wire_rx) = tokio::sync::mpsc::channel::<OwnedWireChunk>(1);
    let encoder = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut reader = BlockingChunkReader::new(data_rx);
        let (sink, raw_bytes, framed_bao_bytes) = nar_v4::encode_validated_reader(
            &mut reader,
            &outboard,
            BlockingChunkWriter::new(wire_tx),
            codec,
            level,
        )?;
        drop(sink);
        Ok::<_, io::Error>((raw_bytes, framed_bao_bytes))
    });
    let (process_result, wire_result, encode_result) = tokio::join!(
        // pass-2: the peer was already charged at the pass-1 spawn (one charge covers both passes).
        pump_process_stdout(process, data_tx, context.source, "pass2"),
        drain_nar_v4_wire(writer, wire_rx),
        encoder
    );
    // Prefer the actual socket error over the secondary broken-pipe errors it
    // induces in the encoder/process pipeline.
    wire_result?;
    let pass2_bytes = process_result.map_err(ProcessServeError::Supply)?;
    let (encoded_raw_bytes, framed_bao_bytes) = encode_result
        .map_err(|error| {
            ProcessServeError::Supply(format!("pass2 Bao encoder worker failed: {error}"))
        })?
        .map_err(|error| {
            ProcessServeError::Supply(format!("pass2 Bao authentication/framing failed: {error}"))
        })?;
    if encoded_raw_bytes != context.source.declared_size
        || pass2_bytes != context.source.declared_size
    {
        return Err(ProcessServeError::Supply(format!(
            "pass2 byte-accounting mismatch: process {pass2_bytes} B, Bao {encoded_raw_bytes} B, declared {} B",
            context.source.declared_size
        )));
    }
    let wire = nar_v4::NarV4WireAccounting::from_framed_bao_bytes(
        context.source.declared_size,
        codec,
        framed_bao_bytes,
    )
    .map_err(|error| {
        ProcessServeError::Supply(format!("pass2 /nar/4 byte accounting failed: {error}"))
    })?;
    Ok((pass2_bytes, wire))
}

/// After the complete request the consumer keeps its write half open and silent.
/// EOF, a reset, or even one trailing byte invalidates the exchange. Return to
/// the caller to cancel and reap producers without draining a hostile stream.
async fn consumer_hung_up<R>(reader: &mut R)
where
    R: AsyncRead + Unpin,
{
    let _ = reader.read(&mut [0u8; 1]).await;
}

enum AdmittedServe {
    Immediate {
        response: NarResponse,
        reservation: Option<InflightReservation>,
    },
    Process {
        source: ReplayableProcessSource,
        reservation: InflightReservation,
    },
}

/// Serve ONE inbound NAR stream, entirely OFF the swarm poll loop: this runs on a
/// task the accept loop spawned, never touching the swarm, so a large or slow serve never
/// stalls kad / identify / other transfers. It reads the 32-byte request digest, admits it
/// through the installed [`ServeGate`], and streams the response:
///
///   * a non-admit ([`Serve::Now`]) or an inline Memory NAR is written straight back;
///   * an admitted process source ([`Serve::OffLoop`]) is produced under the gate's
///     supervisor, RACED against the consumer hanging up so a dropped stream reaps the
///     `nix-store --dump` group (cancellation-safety), with the in-flight [`InflightReservation`]
///     guard held for the whole future so even a drop before the first poll releases the
///     reserve.
///
/// EVERY phase is DEADLINE-BOUND by [`ServeBudget::max_serve_duration`] so a stalled or
/// non-reading consumer cannot park this task (nor, for a Process serve, pin its in-flight
/// reservation) indefinitely.
///
/// An [`AsyncWrite`] that CHARGES the node-wide serve-side EGRESS (upload-rate) shaper (TASK-299)
/// the ACTUAL octets it writes, then forwards to the inner writer. Wrapping the single serve
/// `write_half` charges every compressed-wire octet of EVERY serve path (response header, Bao
/// leaves for both the Memory and Process bodies, the COMPLETE marker, and any decline response) in
/// one place — the correct COMPRESSED-WIRE unit, never an uncompressed NarSize. Only bytes the
/// inner writer ACCEPTS (`Poll::Ready(Ok(n))`) are charged, so a partially-written serve aborted by
/// the deadline or a consumer hangup is charged exactly for what reached the transport, and no
/// octet is double-counted. When no shaper was wired (`None`) it is a transparent pass-through with
/// a single branch of overhead per write.
struct ShapingWriter<W> {
    inner: W,
    shaper: Option<Arc<dyn ServeUploadShaper>>,
}

impl<W> ShapingWriter<W> {
    fn new(inner: W, shaper: Option<Arc<dyn ServeUploadShaper>>) -> Self {
        ShapingWriter { inner, shaper }
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for ShapingWriter<W> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        let poll = std::pin::Pin::new(&mut self.inner).poll_write(cx, buf);
        // Charge ONLY the octets the transport actually accepted this poll (never the requested
        // length), so a short write is charged exactly for what was emitted.
        if let std::task::Poll::Ready(Ok(n)) = &poll
            && let Some(shaper) = &self.shaper
        {
            shaper.charge_wire_octets(*n as u64);
        }
        poll
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_close(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_close(cx)
    }
}

/// Generic over the stream type purely so it is unit-testable over an in-memory mock; the
/// swarm passes a `libp2p::Stream`.
/// Test-only: how many times the serve path invoked [`dump_store_path_nar`]. The unit tests
/// assert a DECLINED serve never reaches it (zero filesystem production) and an admitted one
/// reaches it exactly once.
#[cfg(test)]
static STORE_PATH_DUMP_CALLS: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
struct PausedDump {
    path: PathBuf,
    started: std::sync::mpsc::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

#[cfg(test)]
static PAUSED_DUMP: std::sync::Mutex<Option<PausedDump>> = std::sync::Mutex::new(None);

/// The ONE in-process production call on the serve path: serialise `path` as a NAR bounded by
/// `declared_size` (the admission-bounded, index-verified size - a tree that outgrew it fails
/// closed). Runs on a `spawn_blocking` worker; see [`NarSource::StorePath`].
fn dump_store_path_nar(path: &std::path::Path, declared_size: u64) -> io::Result<Vec<u8>> {
    #[cfg(test)]
    {
        STORE_PATH_DUMP_CALLS.fetch_add(1, Ordering::Relaxed);
        let pause = PAUSED_DUMP.lock().unwrap().take_if(|p| p.path == path);
        if let Some(pause) = pause {
            let _ = pause.started.send(());
            // Dropping the sender on a test panic also unblocks this worker.
            let _ = pause.release.recv();
            return Err(io::Error::other("simulated delayed store read failure"));
        }
    }
    peer_fabric::nar_dump::dump(path, declared_size)
}

/// The stream can stop waiting, but an active filesystem call cannot be
/// interrupted. Keep its slot in the worker and cancel any still-queued job.
/// The same fallback pool bounds probes and dumps for unprofiled embedders.
async fn store_work_before<T: Send + 'static>(
    deadline: tokio::time::Instant,
    permit: Option<Arc<ServeCountPermit>>,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<Result<T, tokio::sync::oneshot::error::RecvError>> {
    static UNPROFILED: Semaphore = Semaphore::const_new(BAO_SERVE_WORKER_MAX_CONCURRENT);
    let fallback = if permit.is_none() {
        Some(UNPROFILED.try_acquire().ok()?)
    } else {
        None
    };
    let (send, receive) = tokio::sync::oneshot::channel();
    let _worker =
        crate::swarm::abort::AbortOnDropHandle::new(tokio::task::spawn_blocking(move || {
            if !send.is_closed() && tokio::time::Instant::now() < deadline {
                let result = work();
                drop((permit, fallback));
                let _ = send.send(result);
            }
        }));
    let result = tokio::time::timeout_at(deadline, receive).await.ok()?;
    (tokio::time::Instant::now() < deadline).then_some(result)
}

pub(crate) async fn serve_stream_with_permit<S>(
    stream: S,
    gate: Arc<ServeGate>,
    peer: PeerId,
    permit: Option<Arc<ServeCountPermit>>,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    serve_stream_with_process_pools(stream, gate, peer, &BAO_WORKER_POOLS, permit).await;
}

#[cfg(test)]
pub(crate) async fn serve_stream<S>(stream: S, gate: Arc<ServeGate>, peer: PeerId)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    serve_stream_with_permit(stream, gate, peer, None).await;
}

/// Test seam for overriding the Bao pools consulted by process-backed pass 1/pass 2 serving.
/// Memory-backed serving does not acquire from the injected process pool. `peer` is the
/// authenticated remote [`PeerId`] (post-Noise) the accept loop observed; it keys the
/// per-peer regenerate amplification budget at [`ServeGate::admit`].
async fn serve_stream_with_process_pools<S>(
    stream: S,
    gate: Arc<ServeGate>,
    peer: PeerId,
    pools: &BaoWorkerPools,
    permit: Option<Arc<ServeCountPermit>>,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let serve_started = tokio::time::Instant::now();
    let (mut read_half, write_half) = stream.split();
    // Wrap the serve write half so the node-wide upload-rate shaper is charged the ACTUAL
    // compressed-wire octets of EVERY write on EVERY serve path. A gate with no wired upload budget
    // (test gates) yields `None` — a transparent pass-through.
    let upload_shaper = gate.upload_shaper();
    let mut write_half = ShapingWriter::new(write_half, upload_shaper);

    // One absolute deadline covers request parsing, both regeneration passes,
    // socket backpressure, COMPLETE, and FIN. It is never renewed per phase.
    let serve_duration = gate.max_serve_duration();
    let deadline_at = serve_started + serve_duration;

    // The serve-side compression policy: what this node is WILLING to do.
    let codec_policy = gate.codec_policy();

    // The request: 32 digest bytes + 1 `accept` codec bitmask byte (TASK-99), bounded - a
    // peer that opens a stream then stalls (sends a partial request, or nothing) cannot park
    // this task forever.
    let mut request = [0u8; 33];
    // The tiny preamble never needs the full large-download allowance.
    let header_deadline = serve_started + serve_duration.min(Duration::from_secs(5));
    match tokio::time::timeout_at(header_deadline, read_half.read_exact(&mut request)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::debug!(%error, "libp2p serve: inbound NAR stream closed before its request");
            return;
        }
        Err(_elapsed) => {
            tracing::debug!(
                ?header_deadline,
                "libp2p serve: inbound NAR request did not arrive within the header deadline"
            );
            return;
        }
    }
    let mut digest = [0u8; 32];
    digest.copy_from_slice(&request[..32]);
    let accept = request[32];
    let content = Blake3Digest::from_bytes(digest);

    // The in-flight reservation - for a Memory serve OR a Process serve - is held HERE, at
    // serve_stream scope, so it lives through production AND the response write. The ceiling
    // then accounts for the produced NAR's memory while it is resident being written, for
    // BOTH source kinds: a consumer that never reads cannot park a reservation-free blocked
    // write and so slip past the ceiling (codex DEEP-gate finding). It was created
    // synchronously at admit, so dropping this task at ANY point after admit - including a
    // drop before the first poll - releases the reserve exactly once (`None` for a non-admit,
    // which reserved nothing).
    let Some(admission) = gate
        .admit_before(content, deadline_at, permit.clone())
        .await
    else {
        return;
    };
    let admitted = match admission {
        Serve::Now {
            response,
            reservation,
        } => AdmittedServe::Immediate {
            response,
            reservation,
        },
        Serve::OffLoop {
            plan, reservation, ..
        } => {
            // The IN-PROCESS store-path plan (the small-NAR lan-share path): the probe
            // answered with INERT metadata (the path + the index-verified size), so this
            // arm is the FIRST point any filesystem production happens - strictly AFTER
            // `admit_plan` checked the stop / unknown / per-NAR / egress / in-flight
            // gates. Ordering mirrors the supervised Process path below: codec
            // negotiation first (a request offering no honourable codec produces and
            // charges nothing), then the ONE-pass amplification charge, then the walk
            // itself on a `spawn_blocking` worker. On success the produced bytes re-enter
            // the Memory write path: the tail below serves them exactly like a resident
            // NAR (Bao proof + body + counters).
            let declared_size = plan.declared_size();
            let store_path = match &plan.source {
                NarSource::StorePath { path } => Some(path.clone()),
                _ => None,
            };
            match store_path {
                Some(dump_path) => {
                    // Codec negotiation BEFORE production, so a hostile accept=0 probe neither
                    // walks the store nor draws amplification budget. The tail re-negotiates with
                    // identical inputs; the choice is a pure function of them, so this early
                    // pass only decides "would it succeed", never changes the wire answer.
                    if let Err(no_codec) =
                        negotiate_serve_codec(accept, &codec_policy, declared_size)
                    {
                        tracing::debug!(
                            %content,
                            %no_codec,
                            "libp2p serve: declining - no common NAR codec offered"
                        );
                        let _ = tokio::time::timeout_at(
                            deadline_at,
                            write_response(
                                &mut write_half,
                                NarResponse::Declined(DeclineReason::NoCommonCodec),
                                WireCodec::Raw,
                                codec_policy.level,
                                &content,
                            ),
                        )
                        .await;
                        return;
                    }
                    // The ONE-pass charge, at the point the work becomes inevitable (charged at
                    // the walk, never refunded - the peer caused it). Over cap -> coalesced Busy,
                    // nothing produced.
                    let over_cap = match gate.serve_in_process_dump_charge(&peer, declared_size) {
                        None => false,
                        Some(charge) => !charge(),
                    };
                    if over_cap {
                        gate.refused_amplification.fetch_add(1, Ordering::Relaxed);
                        tracing::debug!(
                            target: "serve_decline",
                            bound = "amplification",
                            %content,
                            %peer,
                            declared = declared_size,
                            "libp2p serve: declined an in-process store-path dump - authenticated \
                             peer over its per-peer/global amplification budget for this window"
                        );
                        let _ = tokio::time::timeout_at(
                            deadline_at,
                            write_response(
                                &mut write_half,
                                NarResponse::Declined(DeclineReason::Busy),
                                WireCodec::Raw,
                                codec_policy.level,
                                &content,
                            ),
                        )
                        .await;
                        return;
                    }
                    // The walk itself, OFF the poll loop and under the absolute deadline. The
                    // declared size - the index's VERIFIED NarSize - is the serialiser's limit,
                    // and the exactness check below turns a tree that changed since verification
                    // into a supply failure instead of wrong bytes on the wire.
                    // Return ownership of the bytes reservation with the result.
                    // If the stream expires, the worker releases it after the walk.
                    match store_work_before(deadline_at, permit, move || {
                        (dump_store_path_nar(&dump_path, declared_size), reservation)
                    })
                    .await
                    {
                        Some(Ok((Ok(bytes), reservation)))
                            if bytes.len() as u64 == declared_size =>
                        {
                            AdmittedServe::Immediate {
                                response: NarResponse::Nar(Arc::new(bytes)),
                                reservation: Some(reservation),
                            }
                        }
                        outcome => {
                            // Fail closed: a size disagreement, an I/O error, or a failed worker
                            // is a supply failure (the charge stays - the walk was caused; the
                            // reservation releases on return). An EXPIRED deadline cannot write
                            // a decline either, so it only logs and returns.
                            match outcome {
                                Some(Ok((Ok(bytes), _))) => tracing::warn!(
                                    %content,
                                    declared_size,
                                    actual = bytes.len(),
                                    "libp2p serve: store path no longer dumps to its verified size"
                                ),
                                Some(Ok((Err(why), _))) => tracing::warn!(
                                    %content,
                                    %why,
                                    "libp2p serve: in-process store-path dump failed"
                                ),
                                Some(Err(join)) => tracing::warn!(
                                    %content,
                                    %join,
                                    "libp2p serve: store-path dump worker failed"
                                ),
                                None => {
                                    tracing::debug!(
                                        ?serve_duration,
                                        %content,
                                        "libp2p serve: store-path dump timed out or no worker slot available"
                                    );
                                    return;
                                }
                            }
                            gate.declined_supply_failed.fetch_add(1, Ordering::Relaxed);
                            let _ = tokio::time::timeout_at(
                                deadline_at,
                                write_response(
                                    &mut write_half,
                                    NarResponse::Declined(DeclineReason::SupplyFailed),
                                    WireCodec::Raw,
                                    codec_policy.level,
                                    &content,
                                ),
                            )
                            .await;
                            return;
                        }
                    }
                }
                None => match plan.into_replayable_process() {
                    Ok(source) => AdmittedServe::Process {
                        source,
                        reservation,
                    },
                    Err(why) => {
                        tracing::error!(%content, %why, "libp2p serve: admitted process plan was not replayable");
                        return;
                    }
                },
            }
        }
    };

    if let AdmittedServe::Process {
        source,
        reservation: _reservation,
    } = &admitted
    {
        let (codec, reason) = match negotiate_serve_codec(
            accept,
            &codec_policy,
            source.declared_size,
        ) {
            Ok(selected) => selected,
            Err(no_codec) => {
                tracing::debug!(%content, %no_codec, "libp2p serve: declining - no common NAR codec offered");
                let result = tokio::time::timeout_at(
                    deadline_at,
                    write_response(
                        &mut write_half,
                        NarResponse::Declined(DeclineReason::NoCommonCodec),
                        WireCodec::Raw,
                        codec_policy.level,
                        &content,
                    ),
                )
                .await;
                // This is a protocol decline after byte admission, not a completed NAR serve and
                // not a supplier failure. It therefore owns no existing ServeGate counter; the
                // reservation is released when this branch returns. Classify every write outcome
                // explicitly so a failed/expired decline cannot disappear as apparent success.
                match result {
                    Ok(Ok(())) => tracing::debug!(
                        %content,
                        %no_codec,
                        ?serve_duration,
                        total_serve_ns = serve_started.elapsed().as_nanos(),
                        "libp2p serve: no-common-codec decline response completed"
                    ),
                    Ok(Err(ResponseWriteError::Supply(why))) => tracing::error!(
                        %content,
                        %no_codec,
                        %why,
                        ?serve_duration,
                        total_serve_ns = serve_started.elapsed().as_nanos(),
                        "libp2p serve: body-free no-common-codec decline hit an impossible supply failure"
                    ),
                    Ok(Err(ResponseWriteError::Transport(error))) => tracing::debug!(
                        %content,
                        %no_codec,
                        %error,
                        ?serve_duration,
                        total_serve_ns = serve_started.elapsed().as_nanos(),
                        "libp2p serve: failed to write no-common-codec decline response"
                    ),
                    Err(_elapsed) => tracing::debug!(
                        %content,
                        %no_codec,
                        ?serve_duration,
                        total_serve_ns = serve_started.elapsed().as_nanos(),
                        "libp2p serve: absolute deadline expired while writing no-common-codec decline response"
                    ),
                }
                return;
            }
        };
        if codec == WireCodec::Raw {
            tracing::trace!(%content, %reason, "libp2p serve: raw NAR codec (named fallback)");
        }

        // TASK-297 HIGH-2 (charge-at-spawn): the per-authenticated-PeerId regenerate AMPLIFICATION
        // charge is NOT taken here. It is taken ATOMICALLY inside `prepare_process_outboard`, at the
        // point the two-pass dump is about to be SPAWNED (after a Bao permit is held). Charging at the
        // spawn - not at admit, not at codec negotiation, not at first output - means: a request that
        // never reaches the spawn charges nothing (unknown key declined at `admit`; accept=0 declined
        // at codec negotiation above; a cancel while parked on a saturated permit), so there is no
        // cheap-probe global-exhaustion vector; and the charge is NEVER refunded, so a half-close /
        // timeout / error at ANY later point (including the 32 KiB in-child-buffer window before any
        // byte reaches the pipe) leaves the spawned dump charged - the peer caused the work. An
        // over-cap peer is DECLINED at the spawn point with a generic `Busy` (below), producing nothing.
        let cleanup = ServeProcessCleanup::default();
        let exchange_cleanup = cleanup.clone();
        let terminal_close_started = AtomicBool::new(false);
        let exchange = async {
            let process_context = ProcessServeContext {
                source,
                supervisor: &gate.supervisor,
                cleanup: &exchange_cleanup,
                pools,
                inline_buffer_max: gate.inline_pass1_buffer_max,
                proof_dir: gate.proof_dir.as_ref(),
            };
            // The amplification charge rides a pre-spawn gate consulted ATOMICALLY with the OS spawn
            // (HIGH-A). `declined` is flipped by that gate iff it declines, so the caller can tell an
            // over-cap decline (coalesced `Busy`, nothing produced) from a genuine supply failure.
            let declined = Arc::new(AtomicBool::new(false));
            let charge_gate =
                gate.serve_regenerate_pre_spawn_gate(&peer, source.declared_size, &declined);
            let PreparedProcessOutboard {
                replay,
                outboard,
                pass1_bytes,
                proof_preparation_ns,
                buffered_body,
            } = match prepare_process_outboard(process_context, &content, charge_gate, &declined)
                .await
            {
                Ok(prepared) => prepared,
                Err(PrepareError::Declined) => {
                    // Over cap at the spawn point: write the coalesced Busy decline HERE (this
                    // future already holds `write_half`, and the outer `timeout_at` bounds it), so
                    // nothing was produced. The result match only accounts it.
                    let _ = write_response(
                        &mut write_half,
                        NarResponse::Declined(DeclineReason::Busy),
                        WireCodec::Raw,
                        codec_policy.level,
                        &content,
                    )
                    .await;
                    return Err(ProcessServeError::AmplificationDeclined);
                }
                Err(PrepareError::Supply(why)) => return Err(ProcessServeError::Supply(why)),
            };
            let encode_started = std::time::Instant::now();
            write_half
                .write_all(
                    &[
                        &[STATUS_NAR, codec.wire()][..],
                        &source.declared_size.to_le_bytes(),
                    ]
                    .concat(),
                )
                .await
                .map_err(|error| {
                    ProcessServeError::Transport(format!("writing /nar/4 response header: {error}"))
                })?;
            let single_pass = buffered_body.is_some() || replay.is_some();
            let (pass2_bytes, wire) = match buffered_body {
                Some(buffered_body) => {
                    write_buffered_nar_v4(
                        &mut write_half,
                        source.declared_size,
                        pools,
                        outboard,
                        buffered_body,
                        codec,
                        codec_policy.level,
                    )
                    .await?
                }
                None => {
                    write_process_nar_v4(
                        &mut write_half,
                        process_context,
                        outboard,
                        replay,
                        codec,
                        codec_policy.level,
                    )
                    .await?
                }
            };
            write_half
                .write_all(nar_v4::COMPLETE_MARKER)
                .await
                .map_err(|error| {
                    ProcessServeError::Transport(format!("writing /nar/4 COMPLETE: {error}"))
                })?;
            write_half.flush().await.map_err(|error| {
                ProcessServeError::Transport(format!("flushing /nar/4 COMPLETE: {error}"))
            })?;
            terminal_close_started.store(true, Ordering::Release);
            write_half.close().await.map_err(|error| {
                ProcessServeError::Transport(format!("closing /nar/4 response: {error}"))
            })?;
            let encode_transfer_ns = encode_started.elapsed().as_nanos();
            Ok::<_, ProcessServeError>((
                pass1_bytes,
                pass2_bytes,
                wire,
                proof_preparation_ns,
                encode_transfer_ns,
                single_pass,
            ))
        };
        let exchange = tokio::time::timeout_at(deadline_at, exchange);
        tokio::pin!(exchange);
        let result = tokio::select! {
            biased;
            result = &mut exchange => Some(result),
            () = consumer_hung_up(&mut read_half) => {
                if terminal_close_started.load(Ordering::Acquire) {
                    // COMPLETE is flushed and no producer remains. A requester
                    // may now close its request half as soon as it observes
                    // response FIN. Let the already-deadline-bounded close
                    // resolve so simultaneous readiness cannot erase success.
                    Some((&mut exchange).await)
                } else {
                    None
                }
            }
        };
        match result {
            Some(result) => match result {
                Ok(Ok((
                    pass1_bytes,
                    pass2_bytes,
                    wire,
                    proof_preparation_ns,
                    encode_transfer_ns,
                    single_pass,
                ))) => {
                    gate.admitted.fetch_add(1, Ordering::Relaxed);
                    let total_serve_ns = serve_started.elapsed().as_nanos();
                    let pass1_ms =
                        u64::try_from(proof_preparation_ns / 1_000_000).unwrap_or(u64::MAX);
                    let encode_transfer_ms =
                        u64::try_from(encode_transfer_ns / 1_000_000).unwrap_or(u64::MAX);
                    tracing::info!(
                        %content,
                        single_pass,
                        nar_codec = ?codec,
                        pass1_ms,
                        encode_transfer_ms,
                        pass1_bytes,
                        pass2_bytes,
                        proof_bytes = wire.proof_bytes,
                        leaf_count = wire.leaf_count,
                        leaf_length_prefix_bytes = wire.leaf_length_prefix_bytes,
                        encoded_leaf_bytes = wire.encoded_leaf_bytes,
                        response_protocol_bytes = wire.response_protocol_bytes,
                        exchange_protocol_bytes = wire.exchange_protocol_bytes,
                        proof_preparation_ns,
                        encode_transfer_ns,
                        total_serve_ns,
                        "libp2p serve: two-pass bounded Bao regeneration completed"
                    );
                    if let Some(observations) = &gate.observations
                        && let Err(error) = observations.try_send(ServeObservation {
                            content,
                            selected_codec: codec,
                            pass1_bytes,
                            pass2_bytes,
                            proof_preparation_ns,
                            total_serve_ns,
                            wire,
                        })
                    {
                        tracing::debug!(
                            %content,
                            %error,
                            "libp2p serve: bounded process observation was not accepted"
                        );
                    }
                }
                Ok(Err(ProcessServeError::AmplificationDeclined)) => {
                    // TASK-297: over the per-peer/global amplification cap at the spawn point - nothing
                    // was spawned; the coalesced Busy decline was already written inside the exchange.
                    // The honest per-bound accounting is `refused_amplification`.
                    gate.refused_amplification.fetch_add(1, Ordering::Relaxed);
                    tracing::debug!(
                        target: "serve_decline",
                        bound = "amplification",
                        %content,
                        %peer,
                        declared = source.declared_size,
                        "libp2p serve: declined a cold regenerate at spawn - authenticated peer over \
                         its per-peer/global amplification budget for this window (TASK-297)"
                    );
                }
                Ok(Err(ProcessServeError::Supply(why))) => {
                    gate.declined_supply_failed.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(%content, %why, "libp2p serve: two-pass regeneration failed closed");
                }
                Ok(Err(ProcessServeError::Transport(why))) => {
                    tracing::debug!(%content, %why, "libp2p serve: transport failed after process admission");
                }
                Err(_elapsed) => {
                    let (reap_jobs, reap_tail_ns, reap_complete) = cleanup.cancel_and_wait().await;
                    tracing::warn!(
                        %content,
                        ?serve_duration,
                        total_serve_ns = serve_started.elapsed().as_nanos(),
                        reap_jobs,
                        reap_tail_ns,
                        reap_complete,
                        "libp2p serve: absolute serve deadline expired; cancelling producers"
                    );
                }
            },
            None => {
                tracing::debug!(%content, "libp2p serve: consumer hung up; cancelling two-pass regeneration");
                let (reap_jobs, reap_tail_ns, reap_complete) = cleanup.cancel_and_wait().await;
                tracing::info!(%content, reap_jobs, reap_tail_ns, reap_complete, "libp2p serve: consumer-hangup reap tail measured");
            }
        }
        return;
    }

    let AdmittedServe::Immediate {
        response,
        reservation: _reservation,
    } = admitted
    else {
        unreachable!("process serve returned above")
    };

    // Negotiate the wire codec for a NAR body (TASK-99): intersect what the fetcher offered
    // (`accept`) with this node's policy, for a nar of the produced size. The chosen codec is
    // ALWAYS one the fetcher offered; the reason is logged so a raw fallback is never silent
    // (AC#5). If the fetcher offered NO honourable codec (a broken/hostile `accept`; a
    // compliant fetcher always offers raw), that is a protocol error - DECLINE the request
    // rather than ship a codec it never offered. NotHeld/Declined carry no body, so the codec
    // is irrelevant there.
    //
    // Codec capability mixing is within wholesale `/nar/4`; no prior protocol
    // is registered or opened because doing so would silently drop Bao guarantees.
    let (response, codec, level) = match response {
        NarResponse::Nar(bytes) => {
            match negotiate_serve_codec(accept, &codec_policy, bytes.len() as u64) {
                Ok((codec, reason)) => {
                    if codec == WireCodec::Raw {
                        tracing::trace!(%content, %reason, "libp2p serve: raw NAR codec (named fallback)");
                    }
                    (NarResponse::Nar(bytes), codec, codec_policy.level)
                }
                Err(no_codec) => {
                    tracing::debug!(%content, %no_codec, "libp2p serve: declining - no common NAR codec offered");
                    (
                        NarResponse::Declined(DeclineReason::NoCommonCodec),
                        WireCodec::Raw,
                        codec_policy.level,
                    )
                }
            }
        }
        other => (other, WireCodec::Raw, codec_policy.level),
    };

    // The response write, bounded: a consumer that never READS its response (but keeps the
    // stream open, so `consumer_hung_up` above never fired) would otherwise block `write_all`
    // on yamux backpressure forever, holding the reservation and parking this task. The
    // deadline caps that; dropping `write_half` on return resets the substream, and
    // `_reservation` releases as this function returns.
    let served_nar = matches!(&response, NarResponse::Nar(_));
    match tokio::time::timeout_at(
        deadline_at,
        write_response(&mut write_half, response, codec, level, &content),
    )
    .await
    {
        Ok(Ok(())) => {
            if served_nar {
                gate.admitted.fetch_add(1, Ordering::Relaxed);
                tracing::info!(%content, nar_codec = ?codec, "libp2p serve: in-memory NAR served");
            }
        }
        Ok(Err(ResponseWriteError::Supply(why))) => {
            if served_nar {
                gate.declined_supply_failed.fetch_add(1, Ordering::Relaxed);
            }
            tracing::warn!(%why, %content, "libp2p serve: admitted memory supply failed before clean response");
        }
        Ok(Err(ResponseWriteError::Transport(error))) => {
            tracing::debug!(%error, %content, "libp2p serve: failed to write NAR response (consumer gone?)");
        }
        Err(_elapsed) => {
            tracing::debug!(?serve_duration, %content, "libp2p serve: absolute response deadline expired (consumer not reading); dropping");
        }
    }
}

// -------------------------------------------------------------------------
// The substrate-internal supply seam (below the peer_fabric seam; a SEALED,
// plan-based supplier, TASK-150).
// -------------------------------------------------------------------------

/// Where the server REGENERATES a raw NAR from (the task-61 "hold nothing at rest"
/// supply model). Kept private so the source
/// shape stays a backend-internal detail, never crossing the `peer_fabric` seam.
///
/// A raw-NAR REGULAR FILE is deliberately NOT its own variant: it collapses into
/// [`NarSource::Process`] running a daemon-supplied helper (see [`CatalogNarSupplier`]).
/// The reason is cancellation-safety, not taste: a plain in-process
/// file read can wedge uninterruptibly (D-state) on a broken FUSE/NFS mount, which no
/// userspace shutdown deadline can defeat, whereas an owned process group is killed and
/// reaped on shutdown. The SMALL-STORE-PATH exception is [`NarSource::StorePath`]: the
/// lan-share overhead goal (a small path serialised in process beats a WAN round trip) is
/// worth a blocking worker, and the serialiser fails closed at the declared-size bound, so
/// a wedged mount parks ONE bounded `spawn_blocking` worker - never the poll loop.
#[derive(Clone)]
enum NarSource {
    /// The raw NAR is already resident (test/inline supply).
    Memory(Arc<Vec<u8>>),
    /// Regenerate the raw NAR by running `program args` in an OWNED process group and
    /// taking its stdout (`nix-store --dump <path>`, or the raw-NAR helper for a
    /// regular file). Served only by the bounded two-pass v4 regeneration path,
    /// so the child rides in a killable, reaped-on-shutdown job (AC#2).
    Process {
        program: PathBuf,
        args: Vec<OsString>,
        environment: Vec<(OsString, OsString)>,
    },
    /// Regenerate the raw NAR IN PROCESS by walking and serialising this store path
    /// (the inert [`ProbedSource::StorePath`] plan). Produced only by the serve path,
    /// on a `spawn_blocking` worker, only after admission.
    StorePath { path: PathBuf },
}

/// An inert supply plan: the admission `declared_size` learned WITHOUT producing bytes,
/// plus the source production is deferred to. The declared size answers "how big, and do we have it?" so the budget can decline a huge
/// request having allocated nothing (task-72 GAP-1).
#[derive(Clone)]
pub struct NarSupplyPlan {
    declared_size: u64,
    source: NarSource,
}

#[derive(Clone)]
struct ReplayableProcessSource {
    declared_size: u64,
    program: PathBuf,
    args: Vec<OsString>,
    environment: Vec<(OsString, OsString)>,
}

impl ReplayableProcessSource {
    fn stdout_limit(&self) -> Result<usize, String> {
        usize::try_from(self.declared_size).map_err(|_| {
            format!(
                "declared process output {} B does not fit this platform's address space",
                self.declared_size
            )
        })
    }

    fn start(
        &self,
        supervisor: &TaskSupervisorHandle,
        cleanup: &ServeProcessCleanup,
        pass: &'static str,
        // TASK-297 HIGH-A: pass-1 threads the amplification charge here so the supervisor consults it
        // ATOMICALLY with `Command::spawn`. `None` on pass-2 (already charged once at the pass-1 spawn)
        // and whenever no budget is wired.
        charge_gate: Option<PreSpawnGate>,
    ) -> Result<SupervisedProcessStream, String> {
        let stream = supervisor
            .stream_process(
                format!("libp2p-nar-supplier-{pass}"),
                self.program.clone(),
                self.args.clone(),
                self.environment.clone(),
                self.stdout_limit()?,
                charge_gate,
            )
            .map_err(|error| {
                format!(
                    "starting {pass} source process {}: {error}",
                    self.program.display()
                )
            })?;
        cleanup.track(stream.cleanup_ticket());
        Ok(stream)
    }
}

impl NarSupplyPlan {
    /// Check whether an inline plan reuses a caller's entire seed allocation
    /// without exposing the stored bytes or triggering production.
    #[doc(hidden)]
    pub fn shares_seed_storage(&self, seed: &[u8]) -> bool {
        matches!(&self.source, NarSource::Memory(bytes) if std::ptr::eq(bytes.as_slice(), seed))
    }

    /// The uncompressed NAR size, for admission BEFORE any bytes are produced.
    ///
    /// DECLARED-SIZE-BEFORE-PRODUCE (AC#1): for a real node this value comes from the
    /// [`CatalogProbe`] - the daemon's persisted `NarSize` (TASK-82's verified
    /// `NarHashKey -> (StorePath, Blake3Digest, NarSize)` binding), an UNCOMPRESSED NAR
    /// byte count, NOT a compressed FileSize (the recurring unit trap). It is learned
    /// without running the dumper, so a peer that names a huge NAR is declined at
    /// admission having produced nothing.
    pub fn declared_size(&self) -> u64 {
        self.declared_size
    }

    /// Whether producing this plan REQUIRES the off-poll-loop supervised path
    /// rather than the inline [`Self::produce`]: true for a
    /// [`NarSource::Process`] (a `nix-store --dump` / raw-NAR helper that must ride in a
    /// killable, reaped-on-shutdown process group) and for a [`NarSource::StorePath`]
    /// (a blocking filesystem walk that must not run on the poll thread), false for an
    /// already-resident [`NarSource::Memory`]. The swarm serve loop routes both off the poll
    /// thread on this (TASK-193).
    pub(crate) fn requires_supervised_production(&self) -> bool {
        !matches!(self.source, NarSource::Memory(_))
    }

    fn into_replayable_process(self) -> Result<ReplayableProcessSource, String> {
        match self.source {
            NarSource::Process {
                program,
                args,
                environment,
            } => Ok(ReplayableProcessSource {
                declared_size: self.declared_size,
                program,
                args,
                environment,
            }),
            NarSource::Memory(_) => {
                Err("memory NAR cannot enter the two-pass process regeneration path".to_owned())
            }
            NarSource::StorePath { .. } => Err(
                "a store-path NAR is produced by the in-process serve path, not a process"
                    .to_owned(),
            ),
        }
    }

    /// Produce the raw NAR bytes on the SYNCHRONOUS inline swarm-worker path
    /// ([`ServeGate::respond`]). This cycle that path is Memory-only, matching the
    /// module's honest scope note: a real store-dump / regular-file source uses
    /// v4's off-worker two-pass path. A [`NarSource::Process`] reaching this path
    /// is therefore a wiring error, reported loudly rather than buffered or run
    /// un-supervised on the poll thread.
    fn produce(self) -> Result<Arc<Vec<u8>>, String> {
        match self.source {
            NarSource::Memory(bytes) => {
                let actual = bytes.len() as u64;
                if actual != self.declared_size {
                    return Err(format!(
                        "memory NAR produced {actual} B, declared_size is {} B",
                        self.declared_size
                    ));
                }
                Ok(bytes)
            }
            NarSource::Process { program, .. } => Err(format!(
                "a Process/RegularFile NAR source ({}) cannot be produced on the synchronous \
                 swarm-worker path; it requires bounded two-pass /nar/4 regeneration",
                program.display()
            )),
            NarSource::StorePath { path } => Err(format!(
                "a store-path NAR source ({}) cannot be produced on the synchronous \
                 swarm-worker path; it is dumped off the poll loop after admission",
                path.display()
            )),
        }
    }
}

/// The server's supply seam: "of this named digest, how big is it and how do I make
/// it?". NO ENUMERATION (PRD privacy invariant): a single per-digest probe, no `list` /
/// `iter` / `len`. Implemented by a real node over its availability catalog (TASK-158);
/// [`MemoryNarSupplier`] is the in-memory test double.
pub trait Libp2pNarSupplier: Send + Sync {
    /// Only in-memory suppliers can guarantee a nonblocking plan lookup.
    fn plan_may_block(&self) -> bool {
        true
    }

    /// Plan the supply of `content`; `None` iff this node cannot produce it.
    fn plan(&self, content: &Blake3Digest) -> Option<NarSupplyPlan>;
}

/// An in-memory [`Libp2pNarSupplier`] for tests and inline serving: a map of content
/// digest -> raw NAR bytes, with optional declared-size overrides so a test can model a
/// provider that LIES about its NAR size (to bite the task-72 admission gate).
pub struct MemoryNarSupplier {
    nars: std::collections::HashMap<Blake3Digest, Arc<Vec<u8>>>,
    declared_size_overrides: std::collections::HashMap<Blake3Digest, u64>,
}

impl MemoryNarSupplier {
    /// A supplier holding each NAR under its OWN honest content digest
    /// (`BLAKE3(RawNarV1)`), the normal case.
    pub fn new(nars: impl IntoIterator<Item = Vec<u8>>) -> Self {
        Self::from_shared(nars.into_iter().map(Arc::new))
    }

    /// Retain the same immutable allocations used by the provider's announcement tasks.
    pub fn from_shared(nars: impl IntoIterator<Item = Arc<Vec<u8>>>) -> Self {
        MemoryNarSupplier {
            nars: nars
                .into_iter()
                .map(|nar| (Blake3Digest::from_raw_nar(&nar), nar))
                .collect(),
            declared_size_overrides: std::collections::HashMap::new(),
        }
    }

    /// Bind `bytes` under an ARBITRARY `content` digest, even one they do NOT hash to -
    /// a CORRUPT/LYING provider, so a test can prove Bao root authentication rejects
    /// the mismatch rather than trusting the bytes.
    pub fn insert_raw(&mut self, content: Blake3Digest, bytes: Vec<u8>) {
        self.nars.insert(content, Arc::new(bytes));
    }

    /// Make `content` DECLARE `bytes` at admission while its real bytes are a different
    /// size - to bite the task-72 declared-size-before-produce gate.
    pub fn set_declared_size(&mut self, content: Blake3Digest, bytes: u64) {
        self.declared_size_overrides.insert(content, bytes);
    }
}

impl Libp2pNarSupplier for MemoryNarSupplier {
    fn plan_may_block(&self) -> bool {
        false
    }

    fn plan(&self, content: &Blake3Digest) -> Option<NarSupplyPlan> {
        let bytes = self.nars.get(content)?;
        let declared_size = self
            .declared_size_overrides
            .get(content)
            .copied()
            .unwrap_or(bytes.len() as u64);
        Some(NarSupplyPlan {
            declared_size,
            source: NarSource::Memory(Arc::clone(bytes)),
        })
    }
}

// -------------------------------------------------------------------------
// The digest -> store-path REVERSE-MAP seam (TASK-158): how a real node's
// availability catalog answers "of this content digest, how big is it and where do I
// regenerate it from?" WITHOUT the daemon leaking into `fabric-libp2p`.
// -------------------------------------------------------------------------

/// The daemon-internal argument that marks the raw-NAR helper invocation, and the env
/// guard that authorizes it. A [`ProbedSource::RegularFile`] is served by running the
/// daemon's own helper program (supplied to [`CatalogNarSupplier::new`]) as
/// `helper __dump-raw-nar <path>`. The helper BINARY itself lives with the
/// daemon (this crate never dumps a file in-process - see [`NarSource`]); the daemon
/// end-to-end wiring is the follow-up that consumes this seam.
pub const RAW_NAR_HELPER_ARG: &str = "__dump-raw-nar";
const RAW_NAR_HELPER_ENV: &str = "DAEMON_INTERNAL_RAW_NAR_HELPER";
const RAW_NAR_HELPER_VALUE: &str = "v1";

/// Whether THIS process was spawned as the daemon's raw-NAR helper (`helper __dump-raw-nar
/// <path>`) by a [`CatalogNarSupplier`] serving a [`ProbedSource::RegularFile`] - i.e. the
/// authorizing env guard set by [`raw_nar_helper_environment`] is present. A thin binary's
/// `fn main` calls this to gate its `__dump-raw-nar` subcommand, so the raw-file dumper can
/// only be reached through the supervised supply path, never as a user-invokable mode.
/// Store paths are served by a
/// [`ProbedSource::Process`] (`nix-store --dump`) and never spawn this helper.
pub fn raw_nar_helper_authorized() -> bool {
    std::env::var(RAW_NAR_HELPER_ENV).ok().as_deref() == Some(RAW_NAR_HELPER_VALUE)
}

fn raw_nar_helper_environment() -> Vec<(OsString, OsString)> {
    vec![(
        OsString::from(RAW_NAR_HELPER_ENV),
        OsString::from(RAW_NAR_HELPER_VALUE),
    )]
}

/// An inert supply record a [`CatalogProbe`] answers for ONE named digest: the
/// admission `declared_size` (learned WITHOUT producing bytes) and a source the node can
/// regenerate from on demand. The PUBLIC, substrate-neutral shape the daemon's catalog
/// fills; it deliberately mirrors the private [`NarSupplyPlan`]/[`NarSource`] without
/// exposing them (the sealed-supplier decision).
pub struct ProbedSupply {
    /// Uncompressed NAR size for admission (task-72 GAP-1: size before production). For
    /// a store path this is the daemon's persisted `NarSize` (TASK-82); NOT a compressed
    /// FileSize (unit trap).
    pub declared_size: u64,
    /// How to regenerate the bytes on demand.
    pub source: ProbedSource,
}

/// Where a probed digest is regenerated from. DATA ONLY - no callback, lock guard, or
/// index handle - so the provider consumes it without reaching back into the daemon
/// catalog (the edge stays `daemon -> fabric-libp2p`, never the reverse).
pub enum ProbedSource {
    /// Run this program with these args in an owned process group; its stdout is the raw
    /// NAR. For a store path the daemon fills this with its `nix-store --dump <path>`
    /// invocation.
    Process {
        program: PathBuf,
        args: Vec<OsString>,
    },
    /// Dump this raw-NAR regular file verbatim (via the daemon's raw-NAR helper).
    RegularFile(PathBuf),
    /// Regenerate the raw NAR IN PROCESS at serve time by walking and serialising this store
    /// path (peer-fabric's shared NAR serialiser) on a `spawn_blocking` worker, strictly AFTER
    /// the serve was admitted. The probe emits this variant only from INERT metadata - the
    /// caller-named-digest catalog record's verified `NarSize` is at most
    /// [`peer_fabric::nar_dump::IN_PROCESS_MAX_BYTES`] - so probing costs no filesystem
    /// production, and a declined (Busy) request walks nothing. Like a `Process` source, a
    /// serve is charged ONE regeneration pass against the amplify budget before the walk;
    /// the dump is bounded by the declared size, so a tree that changed since verification
    /// fails closed instead of producing unbounded bytes.
    StorePath(PathBuf),
    /// The raw NAR is already in memory (test/inline supply).
    Memory(Arc<Vec<u8>>),
}

/// A read-only, CALLER-NAMED-digest probe of a supply catalog. The provider holds
/// `Arc<dyn CatalogProbe>` and NEVER names the daemon's concrete catalog types, so
/// `fabric-libp2p` carries no edge back to `daemon-core`; the daemon availability index
/// implements it over its inert catalog handle (TASK-82/146).
///
/// NO ENUMERATION (PRD privacy invariant): one caller-supplied digest -> optional
/// record. There is deliberately no `list` / `iter` / `len` - a peer may learn yes/no
/// about a digest it can already name, never what a node holds.
pub trait CatalogProbe: Send + Sync {
    /// Probe `content`; `Some` iff this node can currently regenerate it.
    fn probe(&self, content: &Blake3Digest) -> Option<ProbedSupply>;
}

/// The [`Libp2pNarSupplier`] a REAL node uses: an inert read-only supply catalog reached
/// through the [`CatalogProbe`] seam. The provider can only serve what the availability writer already published; it cannot
/// derive, persist, announce, or enumerate the index.
///
/// The daemon end-to-end wiring that builds this over its `AvailabilityIndex` and serves
/// a real `/nix/store` (replacing the `--libp2p-seed-nar` `MemoryNarSupplier`) is
/// TASK-191; production through it is cancellation-safe via v4's two
/// supervised regeneration passes.
pub struct CatalogNarSupplier {
    catalog: Arc<dyn CatalogProbe>,
    /// The daemon's raw-NAR helper program, run for a [`ProbedSource::RegularFile`].
    helper_program: PathBuf,
}

impl CatalogNarSupplier {
    /// A supplier that regenerates through `catalog`, running `helper_program` for
    /// regular-file sources.
    pub fn new(catalog: impl CatalogProbe + 'static, helper_program: impl Into<PathBuf>) -> Self {
        CatalogNarSupplier {
            catalog: Arc::new(catalog),
            helper_program: helper_program.into(),
        }
    }
}

impl Libp2pNarSupplier for CatalogNarSupplier {
    fn plan(&self, content: &Blake3Digest) -> Option<NarSupplyPlan> {
        let record = self.catalog.probe(content)?;
        let source = match record.source {
            ProbedSource::Process { program, args } => NarSource::Process {
                program,
                args,
                environment: Vec::new(),
            },
            ProbedSource::RegularFile(path) => NarSource::Process {
                program: self.helper_program.clone(),
                args: vec![OsString::from(RAW_NAR_HELPER_ARG), path.into_os_string()],
                environment: raw_nar_helper_environment(),
            },
            ProbedSource::StorePath(path) => NarSource::StorePath { path },
            ProbedSource::Memory(bytes) => NarSource::Memory(bytes),
        };
        Some(NarSupplyPlan {
            declared_size: record.declared_size,
            source,
        })
    }
}

/// An ADDITIVE supply seam (TASK-278): a provider that serves from SEVERAL suppliers at once
/// (e.g. the in-memory `--libp2p-seed-nar` [`MemoryNarSupplier`] AND the on-demand
/// `--libp2p-provide-store` / announce-after-fetch [`CatalogNarSupplier`]). The two are NOT
/// mutually exclusive - each answers [`plan`](Libp2pNarSupplier::plan) with `Option`, so the
/// union simply asks each leg in order and takes the FIRST that can produce the digest. Seeds and
/// store provisions are DISTINCT content digests, so at most one leg answers any given probe;
/// order only decides an (identical-bytes, content-addressed) tie.
///
/// NO ENUMERATION is preserved: the union exposes only the same single-digest `plan` probe, never
/// a `list`/`iter`/`len` - it cannot reveal what any leg holds beyond a caller-named digest.
pub struct UnionNarSupplier(Vec<Arc<dyn Libp2pNarSupplier>>);

impl UnionNarSupplier {
    /// Union the given legs; each is asked in order and the FIRST that can produce the digest wins.
    /// The leg vector is PRIVATE (this constructor is the only way in), so no caller can reach past
    /// the single-digest `plan` probe into a `list`/`iter`/`len` over the union - the NO-ENUMERATION
    /// invariant is type-enforced, not just documented.
    pub fn new(legs: Vec<Arc<dyn Libp2pNarSupplier>>) -> Self {
        Self(legs)
    }
}

impl Libp2pNarSupplier for UnionNarSupplier {
    fn plan_may_block(&self) -> bool {
        self.0.iter().any(|leg| leg.plan_may_block())
    }

    fn plan(&self, content: &Blake3Digest) -> Option<NarSupplyPlan> {
        self.0.iter().find_map(|supplier| supplier.plan(content))
    }
}

// -------------------------------------------------------------------------
// The task-72 admission gate, driven on the swarm worker for each inbound request.
// -------------------------------------------------------------------------

/// What the admission gate has done since it started serving. Counters, not a log,
/// because the useful question ("is this node refusing work, and why") is a rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ServeCounters {
    /// Requests admitted and served.
    pub admitted: u64,
    /// Declined: the declared NAR size is over the per-NAR budget.
    pub declined_too_large: u64,
    /// Declined: admitting it would exceed the in-flight budget.
    pub declined_busy: u64,
    /// Declined: neither held nor producible (the supplier said `None`).
    pub declined_unknown: u64,
    /// Declined: the supplier knew the digest but could not produce the bytes.
    pub declined_supply_failed: u64,
    /// Requests answered NotHeld because the session had stopped admitting (the
    /// [`ServeHandle`](peer_fabric::ServeHandle) was dropped).
    pub refused_stopped: u64,
    /// Declined: the authenticated peer exceeded its per-peer (or the global) regenerate
    /// AMPLIFICATION budget for this window (TASK-297). Distinct from `declined_busy` (the
    /// in-flight ceiling) so the operator surface honestly names WHICH bound fired; on the
    /// wire the refusal is coalesced into a generic `Busy` decline so a hostile peer is not
    /// handed a precise oracle about its own remaining budget.
    pub refused_amplification: u64,
    /// Declined: this node's per-window compressed-wire EGRESS budget (upload-rate, TASK-299)
    /// was already spent when the request was admitted, so the serve was declined to bound
    /// uplink saturation. Distinct from `declined_busy` (the in-flight uncompressed-NAR-byte
    /// ceiling) and `refused_amplification` (the per-peer regenerate cap) so the operator
    /// surface honestly names WHICH bound fired; on the wire it is coalesced into a generic
    /// `Busy` decline (no precise remaining-budget oracle for a hostile peer).
    pub refused_upload_rate: u64,
    /// Declined: the per-profile CONCURRENT-SERVE COUNT ceiling (`concurrent_serves_count`, TASK-303,
    /// tightening TASK-120 AC#3) was already full when an inbound `/nar` stream was ACCEPTED. The count
    /// is now reserved at the ACCEPT LOOP ([`ServeGate::try_acquire_serve_count`], before the request
    /// digest is read), so an over-ceiling stream is DROPPED pre-admission — NO decline frame is written
    /// on the wire (a spawned decline-writer would itself be an unbounded pre-admission task). The
    /// fetcher observes a closed stream (`Unavailable`) and moves to its next offer, then upstream.
    /// Distinct from
    /// `declined_busy` (the in-flight uncompressed-NAR-BYTE ceiling, an admit-time decline) so the
    /// operator surface — and the biting test — honestly names WHICH bound fired.
    pub declined_concurrency: u64,
}

/// One successfully completed process-backed `/nar/4` serve, observed after COMPLETE, flush,
/// and clean FIN. This is an event stream for evidence/telemetry, not mutable serve state.
#[derive(Debug, Clone)]
pub struct ServeObservation {
    pub content: Blake3Digest,
    pub selected_codec: WireCodec,
    pub pass1_bytes: u64,
    pub pass2_bytes: u64,
    pub proof_preparation_ns: u128,
    pub total_serve_ns: u128,
    pub wire: nar_v4::NarV4WireAccounting,
}

/// The per-authenticated-PeerId AMPLIFICATION cap consulted BEFORE the expensive cold
/// regenerate (`nix-store --dump`) on the serve path (TASK-297). It is the serve-side analog
/// of the responder hold-query ledger (TASK-229): a hostile peer that opens repeated
/// exact-key serve requests would otherwise drive UNBOUNDED regenerate work, since a
/// Process-backed serve re-runs the dump on every request (nothing is held at rest and the
/// gate caches no produced bytes). This trait lets the substrate-neutral composition root
/// inject an ENFORCED per-peer/global regenerate budget (a `daemon_core::PeerDeriveLedger`
/// behind the seam) WITHOUT `fabric_libp2p` depending on the daemon: the gate consults it,
/// keyed by the libp2p [`PeerId`] the accept loop authenticated (post-Noise), and DECLINES a
/// serve whose regenerate the budget refuses.
///
/// It is an ENFORCED CEILING, not a capacity hint: a `false` return means the serve MUST NOT
/// regenerate (the request is declined with nothing produced). Only the expensive production
/// sources are charged - the supervised (Process) source and the in-process store-path walk
/// (ONE pass, see [`ServeGate::serve_in_process_dump_charge`]) - and ONLY at the point the work
/// becomes inevitable (the spawn for a Process source; the walk for a store path; both AFTER
/// `admit` accepted the known content and codec negotiation succeeded). A request that
/// does NO regenerate work - unknown key, over-size, no common codec, or a cancel before the spawn -
/// is never consulted; a cheap in-memory (seed) serve is never consulted (mirroring how the responder
/// ledger draws no budget on a warm answer).
///
/// CHARGE-AT-SPAWN, NEVER REFUND (TASK-297 HIGH-2): the charge is a SINGLE atomic check-and-add at the
/// point the two-pass dump is about to be spawned - the point the regenerate WORK BECOMES INEVITABLE.
/// There is no reserve/commit/release lifecycle and no refund path: a half-close / timeout / error at
/// ANY later point (including the whole dump completing inside the child's stdio buffer before a byte
/// reaches the pipe) leaves the spawn charged, because the peer already caused the work. This is what
/// closes the six-round chase of the commit window: the charge does not depend on OBSERVING output.
pub trait ServeDeriveAdmission: Send + Sync {
    /// CHARGE `dumps` fresh dump EXECUTIONS totalling `nar_bytes` UNCOMPRESSED NAR bytes to the
    /// authenticated `peer`, atomically, and return `true` to ADMIT the spawn or `false` to DECLINE
    /// (a per-peer or global amplification ceiling is exhausted for this window - the caller declines
    /// the serve, nothing produced; NO row is inserted for a declined peer). A libp2p `/nar` serve
    /// passes `dumps == `[`SERVE_DUMP_PASSES`]` because it regenerates the source up to TWICE (bao
    /// pass-1 outboard + pass-2 authenticate), so ONE charge at the pass-1 spawn covers up to 2 passes.
    /// A serve cancelled after pass-1 does fewer than two but is still charged the full two (no refund):
    /// the charge is the worst-case ceiling a peer can induce, not the exact work per serve.
    fn charge_regenerate(&self, peer: &PeerId, nar_bytes: u64, dumps: u32) -> bool;
}

/// The node-wide SERVE-side NAR-BODY EGRESS (upload-rate) shaper consulted on the `/nar` serve path
/// (TASK-299) — the compressed-wire analog of [`ServeDeriveAdmission`]. Where the serve budget
/// bounds the UNCOMPRESSED-NAR size of ONE serve and the aggregate in-flight bytes, and the
/// derive cap bounds regenerate WORK, this bounds the COMPRESSED-WIRE OCTETS this node emits as NAR
/// BODIES over TIME, so a node cannot be driven to saturate its uplink by a stream of serve requests.
///
/// It lets the substrate-neutral composition root inject a per-window NAR-BODY egress ceiling
/// (a `daemon_core::UploadRateLedger` behind the seam) WITHOUT `fabric_libp2p` depending on the
/// daemon. Two operations, mirroring the ledger:
///
/// * [`admit_upload`](Self::admit_upload) is consulted at serve ADMISSION and returns `false`
///   when the current window's emitted octets are already at/over the cap — the NAR-body serve is
///   then DECLINED (coalesced `Busy`, no NAR body produced), which bounds SUSTAINED body egress.
/// * [`charge_wire_octets`](Self::charge_wire_octets) is called as the serve writes, charging
///   the ACTUAL octets handed to the transport (the correct COMPRESSED-WIRE unit — never an
///   uncompressed NarSize), so partial/aborted serves are charged for what they emitted.
///
/// HONEST SCOPE (do not overclaim): this bounds the amplifying NAR-BODY egress. The few-byte
/// protocol-control responses (the `Declined(Busy)`/`NotHeld` frame written on a decline) are each
/// gated by an inbound request, so they are non-amplifying and are NOT bounded by the cap — the
/// writer charges them (honest accounting) but a spent window does not stop them.
///
/// It is NODE-WIDE, not per-peer: upload-rate bounds this node's finite uplink (one aggregate
/// resource), so there is no per-peer subdivision and no Sybil bypass to close (minting PeerIds
/// cannot widen a fixed uplink budget).
pub trait ServeUploadShaper: Send + Sync {
    /// ADMIT (`true`) or DECLINE (`false`) beginning one serve's NAR-body egress, based on whether
    /// this node's per-window compressed-wire budget still has room. A declined serve produces no
    /// NAR body (the caller surfaces a coalesced `Busy` — a few request-gated control bytes still go
    /// out, outside the shaped envelope).
    fn admit_upload(&self) -> bool;
    /// CHARGE `octets` of ACTUAL compressed-wire egress just written for the current serve to
    /// the node-wide window. Called incrementally as bytes reach the transport.
    fn charge_wire_octets(&self, octets: u64);
}

/// The number of times the libp2p `/nar/4` serve re-executes a supervised (Process) source per
/// request: bao PASS-1 builds the outboard (one full regenerate + hash) and PASS-2 regenerates and
/// authenticates against it (a second). The amplification charge counts BOTH so the advertised
/// per-peer/global ceilings equal the real work a peer can induce (TASK-297 HIGH-3), rather than
/// under-counting by 2x.
pub const SERVE_DUMP_PASSES: u32 = 2;

/// The admission gate: the budget, the supplier, and what is in flight. Shared (via
/// [`Arc`]) between the swarm worker (which calls [`respond`](ServeGate::respond) on
/// each inbound request) and the serve teardown guard (which flips
/// [`stop`](ServeGate::stop)).
pub struct ServeGate {
    budget: ServeBudget,
    /// The serve-side link-compression policy (TASK-99): whether/at what level this node
    /// compresses a served nar, intersected per request with the fetcher's `accept` bitmask.
    /// Raw is always available; this only decides when zstd is offered.
    codec_policy: ServeCodecPolicy,
    supplier: Arc<dyn Libp2pNarSupplier>,
    /// The supervisor OFF-loop Process production runs under (TASK-193): a
    /// [`NarSource::Process`] source rides in killable, reaped-on-shutdown process groups
    /// for both v4 passes. A [`TaskSupervisorHandle::disconnected`]
    /// handle disables Process serving (every Process serve is `Declined(SupplyFailed)`),
    /// which is exactly what a Memory-only server wants; a serving fabric threads a live
    /// handle from the supervisor it owns.
    supervisor: TaskSupervisorHandle,
    /// The per-authenticated-PeerId regenerate AMPLIFICATION cap (TASK-297), consulted in
    /// [`admit`](Self::admit) BEFORE admitting a supervised (Process) regenerate. `None` for a
    /// server the composition root did not wire a budget onto (every in-process test gate, and
    /// the pure Memory serve path, which is never charged). When `Some`, a Process serve whose
    /// regenerate the budget refuses is DECLINED with nothing produced.
    derive_admission: Option<Arc<dyn ServeDeriveAdmission>>,
    /// The node-wide serve-side EGRESS (upload-rate) shaper (TASK-299), consulted in
    /// [`admit_plan`](Self::admit_plan) to DECLINE a serve once this window's compressed-wire
    /// egress budget is spent, and threaded into the response writer to charge ACTUAL octets.
    /// `None` for a server the composition root wired no upload budget onto (every in-process
    /// test gate; a non-serving fabric). When `Some`, an over-budget window declines further
    /// serves until it rolls.
    upload_shaper: Option<Arc<dyn ServeUploadShaper>>,
    /// The per-profile CONCURRENT-SERVE COUNT ceiling (TASK-303, tightening TASK-120 AC#3), the frozen
    /// `concurrent_serves_count` the composition root wires from the verified profile budget via
    /// [`Libp2pServer::set_serve_concurrency`]. `None` for a server no count was wired onto (every
    /// in-process test gate; the Memory-only path) — then serving is bounded only by the in-flight
    /// BYTE ceiling and the Bao worker pool, exactly as before. When `Some(n)`, at most `n` serves
    /// may be IN FLIGHT at once: the `n+1`th ACCEPTED stream is DROPPED pre-admission (no wire frame),
    /// a COUNT bound distinct from the in-flight-byte ceiling (which a flood of tiny NARs slips under)
    /// and stricter than the 64-slot Bao worker pool. Reserved at the ACCEPT LOOP by
    /// [`ServeGate::try_acquire_serve_count`] (before the request digest is read), released by the
    /// [`ServeCountPermit`] guard held through the whole serve so an abandoned stream can never leak a
    /// slot. This is what makes the `n` bound cover PRE-admission accepted streams, not just admitted
    /// serves (the pre-TASK-303 admit-time CAS bounded only parsed+admitted serves).
    max_concurrent_serves: Option<u64>,
    /// The SSOT count of serves currently IN FLIGHT (a count permit acquired, not yet released).
    /// Reserved at the ACCEPT loop by [`ServeGate::try_acquire_serve_count`] against
    /// [`max_concurrent_serves`](Self::max_concurrent_serves) and released by the [`ServeCountPermit`]
    /// guard's `Drop` — the SAME reserve/guard-at-acquire discipline as
    /// [`inflight_bytes`](Self::inflight_bytes), so a stream dropped before its first poll releases its
    /// slot. Always present (an `AtomicU64` starting at 0); it simply does nothing when
    /// `max_concurrent_serves` is `None`. SERVER-owned and shared across serve sessions (not per-gate),
    /// so the ceiling holds across a teardown->re-serve handoff.
    inflight_serves: Arc<AtomicU64>,
    /// Cleared by the serve teardown guard's `Drop`: the SYNCHRONOUS stop-admitting
    /// signal. Once `false`, [`respond`](ServeGate::respond) answers `NotHeld` without
    /// consulting the supplier, so dropping the handle stops admission the instant it
    /// runs, independent of the (best-effort, async) worker uninstall command.
    active: AtomicBool,
    /// The single source of truth for in-flight bytes. Reserved BEFORE production and
    /// released after, so the in-flight ceiling is checked against real reservations. Held
    /// behind an [`Arc`] so an [`InflightReservation`] guard can own the decrement WITHOUT a
    /// back-reference to the whole gate: the guard is constructed synchronously at admit and
    /// moved into the production future, so dropping that future at ANY point - even before
    /// its first poll - releases the reserve (TASK-193; the DEEP-gate pre-first-poll leak).
    inflight_bytes: Arc<AtomicU64>,
    admitted: AtomicU64,
    declined_too_large: AtomicU64,
    declined_busy: AtomicU64,
    declined_unknown: AtomicU64,
    declined_supply_failed: AtomicU64,
    refused_stopped: AtomicU64,
    refused_amplification: AtomicU64,
    refused_upload_rate: AtomicU64,
    /// Declined: the CONCURRENT-SERVE COUNT ceiling (`max_concurrent_serves`) was already full when an
    /// inbound `/nar` stream was ACCEPTED (TASK-303, tightening TASK-120 AC#3). The over-ceiling stream
    /// is DROPPED pre-admission (no wire frame; the fetcher gets `Unavailable` and falls back), NOT declined at
    /// admit time. Distinct from `declined_busy` (the in-flight uncompressed-NAR-BYTE ceiling) so the
    /// operator surface — and the biting test — honestly names WHICH bound fired.
    declined_concurrency: AtomicU64,
    pub(crate) proof_dir: Option<crate::proof_cache::LockedDir>,
    inline_pass1_buffer_max: Option<u64>,
    observations: Option<tokio::sync::mpsc::Sender<ServeObservation>>,
}

impl ServeGate {
    /// A gate serving `supplier` under `budget`, admitting until [`stop`](Self::stop).
    /// Off-loop [`NarSource::Process`] production runs under `supervisor` (TASK-193); pass
    /// [`TaskSupervisorHandle::disconnected`] for a Memory-only server that never needs it.
    pub fn new(
        budget: ServeBudget,
        supplier: Arc<dyn Libp2pNarSupplier>,
        supervisor: TaskSupervisorHandle,
    ) -> Self {
        // Destructure the seam budget EXHAUSTIVELY so a new `peer_fabric::ServeBudget` field fails THIS
        // build rather than being silently unenforced by the gate. All three are now
        // enforced: the per-NAR and in-flight ceilings in `admit_plan`, and (TASK-157)
        // `max_serve_duration` as one absolute deadline around the complete exchange.
        let ServeBudget {
            max_nar_bytes_uncompressed_nar: _,
            max_inflight_bytes_uncompressed_nar: _,
            max_serve_duration: _,
        } = budget;
        ServeGate {
            budget,
            codec_policy: ServeCodecPolicy::default(),
            supplier,
            supervisor,
            derive_admission: None,
            upload_shaper: None,
            max_concurrent_serves: None,
            inflight_serves: Arc::new(AtomicU64::new(0)),
            active: AtomicBool::new(true),
            inflight_bytes: Arc::new(AtomicU64::new(0)),
            admitted: AtomicU64::new(0),
            declined_too_large: AtomicU64::new(0),
            declined_busy: AtomicU64::new(0),
            declined_unknown: AtomicU64::new(0),
            declined_supply_failed: AtomicU64::new(0),
            refused_stopped: AtomicU64::new(0),
            refused_amplification: AtomicU64::new(0),
            refused_upload_rate: AtomicU64::new(0),
            declined_concurrency: AtomicU64::new(0),
            proof_dir: None,
            inline_pass1_buffer_max: Some(INLINE_PASS1_BUFFER_MAX),
            observations: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_inline_pass1_buffer_max(mut self, max: Option<u64>) -> Self {
        self.inline_pass1_buffer_max = max;
        self
    }

    /// Wire the per-profile CONCURRENT-SERVE COUNT ceiling (TASK-303, tightening TASK-120 AC#3): at
    /// most `n` serves may be in flight at once; the `n+1`th ACCEPTED stream is DROPPED pre-admission
    /// (no wire frame; the fetcher gets `Unavailable` and falls back). Builder-style so the many existing `new`
    /// call sites (and every Memory-only test gate) stay unbounded-by-count exactly as before; a serving
    /// fabric's composition root wires the frozen `concurrent_serves_count` here via
    /// [`Libp2pServer::set_serve_concurrency`]. A `0` count means "serve nothing by count" — but a
    /// non-serving profile installs no serve gate at all, so in practice this is only wired with the
    /// serving profiles' `64` (matching the Bao serve-worker pool). Reserved at the accept loop by
    /// [`try_acquire_serve_count`](Self::try_acquire_serve_count).
    ///
    /// `shared_counter` is the in-flight-serve COUNT this gate reserves against. It MUST be SHARED
    /// across successor serve sessions on the same [`Libp2pServer`] (owned by the server, not minted
    /// per-gate): a supported teardown→re-serve HANDOFF keeps the OLD gate's reservations live while a
    /// SUCCESSOR gate admits new ones, so a per-gate counter starting at 0 would let the handoff admit
    /// `2n` (codex P2). Sharing the counter makes the `n` ceiling hold ACROSS the handoff.
    pub fn with_serve_concurrency(
        mut self,
        max_concurrent_serves: u64,
        shared_counter: Arc<AtomicU64>,
    ) -> Self {
        self.max_concurrent_serves = Some(max_concurrent_serves);
        self.inflight_serves = shared_counter;
        self
    }

    /// Wire the per-authenticated-PeerId regenerate AMPLIFICATION cap (TASK-297) this gate
    /// consults before admitting a supervised (Process) regenerate. Builder-style so the many
    /// existing `new` call sites (and the Memory-only serve path) stay unchanged; a server the
    /// composition root wires a budget onto sets it here via [`Libp2pServer::set_derive_admission`].
    pub fn with_derive_admission(mut self, admission: Arc<dyn ServeDeriveAdmission>) -> Self {
        self.derive_admission = Some(admission);
        self
    }

    /// Wire the node-wide serve-side EGRESS (upload-rate) shaper (TASK-299) this gate consults in
    /// [`admit_plan`](Self::admit_plan) and threads into the response writer. Builder-style so the
    /// many existing `new` call sites (and every Memory-only test gate) stay unchanged; a server
    /// the composition root wires an upload budget onto sets it here via
    /// [`Libp2pServer::set_upload_shaper`].
    pub fn with_upload_shaper(mut self, shaper: Arc<dyn ServeUploadShaper>) -> Self {
        self.upload_shaper = Some(shaper);
        self
    }

    /// The node-wide upload shaper this gate was wired with, if any. Threaded into the response
    /// writer ([`serve_stream_with_permit`]) so the ACTUAL compressed-wire octets are charged as they are
    /// written, independent of the admission decline check.
    pub(crate) fn upload_shaper(&self) -> Option<Arc<dyn ServeUploadShaper>> {
        self.upload_shaper.clone()
    }

    /// Subscribe to successful process-backed serve observations. Emission is a non-blocking
    /// `try_send` after `write_half.close()` succeeds; a full or closed receiver is logged and
    /// dropped, so telemetry cannot backpressure a completed transfer or grow without bound.
    pub fn with_observations(
        mut self,
        sender: tokio::sync::mpsc::Sender<ServeObservation>,
    ) -> Self {
        self.observations = Some(sender);
        self
    }

    /// Set the serve-side link-compression policy (TASK-99). Builder-style so a fabric can
    /// configure the level / disable zstd without churning the `new` signature; the default
    /// ([`ServeCodecPolicy::default`]) offers zstd at [`peer_fabric::DEFAULT_ZSTD_LEVEL`].
    pub fn with_codec_policy(mut self, policy: ServeCodecPolicy) -> Self {
        self.codec_policy = policy;
        self
    }

    /// The serve-side link-compression policy, read by [`serve_stream_with_permit`] to negotiate the
    /// per-request codec against the fetcher's `accept` bitmask.
    pub(crate) fn codec_policy(&self) -> ServeCodecPolicy {
        self.codec_policy
    }

    /// Stop admitting new requests (the synchronous teardown signal). Idempotent.
    pub fn stop(&self) {
        self.active.store(false, Ordering::Release);
    }

    /// A snapshot of the admission counters.
    pub fn counters(&self) -> ServeCounters {
        ServeCounters {
            admitted: self.admitted.load(Ordering::Relaxed),
            declined_too_large: self.declined_too_large.load(Ordering::Relaxed),
            declined_busy: self.declined_busy.load(Ordering::Relaxed),
            declined_unknown: self.declined_unknown.load(Ordering::Relaxed),
            declined_supply_failed: self.declined_supply_failed.load(Ordering::Relaxed),
            refused_stopped: self.refused_stopped.load(Ordering::Relaxed),
            refused_amplification: self.refused_amplification.load(Ordering::Relaxed),
            refused_upload_rate: self.refused_upload_rate.load(Ordering::Relaxed),
            declined_concurrency: self.declined_concurrency.load(Ordering::Relaxed),
        }
    }

    /// Reserve ONE slot of the per-profile CONCURRENT-SERVE COUNT ceiling (TASK-303), consulted by
    /// the accept loop BEFORE it spawns a per-stream serve task — so the `n` bound also covers
    /// PRE-admission accepted streams (a peer that opens a stream but never sends an admissible
    /// request), not just parsed+admitted serves as the old admit-time CAS did (TASK-120 AC#3).
    ///
    /// This is the SINGLE place the count is reserved (the admit-time CAS was removed): the returned
    /// [`ServeCountPermit`] is held through admission AND the serve, so accept-path and admitted
    /// serves share ONE ceiling rather than double-counting. Reserves against the SERVER-owned shared
    /// counter with the same saturating CAS loop as before, so the `n` bound holds ACROSS a
    /// teardown→re-serve handoff (a successor gate sharing the counter sees the predecessor's live
    /// permits). A gate with no ceiling wired returns [`ServeCountAcquire::Unbounded`] (the
    /// count-unbounded path, e.g. every Memory-only test gate).
    pub(crate) fn try_acquire_serve_count(&self) -> ServeCountAcquire {
        let Some(max) = self.max_concurrent_serves else {
            return ServeCountAcquire::Unbounded;
        };
        loop {
            let held = self.inflight_serves.load(Ordering::Acquire);
            let want = held.saturating_add(1);
            if want > max {
                self.declined_concurrency.fetch_add(1, Ordering::Relaxed);
                return ServeCountAcquire::Full;
            }
            if self
                .inflight_serves
                .compare_exchange_weak(held, want, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return ServeCountAcquire::Admitted(ServeCountPermit {
                    serves: Arc::clone(&self.inflight_serves),
                    peer: None,
                });
            }
        }
    }

    /// The accept-loop admission decision for ONE accepted inbound /nar stream (TASK-303): acquire a
    /// concurrent-serve count permit against the CURRENT serve gate (the accept loop snapshots it
    /// per stream). Returns [`StreamAdmission::Spawn`] (with the permit, or `None` when a wired gate
    /// carries no count ceiling) to spawn the serve task, or [`StreamAdmission::Decline`] to DROP the
    /// stream. An associated fn over the snapshot so the production accept loop and its mutation-bite
    /// test both drive the EXACT same admission.
    ///
    /// FAIL-CLOSED on a MISSING gate (TASK-303 HIGH#1, codex): when no serve gate is installed
    /// (`None` — the listener opens BEFORE the count-wired gate is installed, and any teardown window
    /// where the slot is cleared), the accepted stream is DECLINED, NOT spawned. A missing gate is not
    /// "serve unbounded": this node is not (yet) configured to serve, so spawning a per-stream serve
    /// task would be an UNBOUNDED pre-admission task the profile `concurrent_serves_count` cannot bound
    /// (the count ceiling lives ON the gate). Declining drops the stream; the fetcher gets
    /// `Unavailable` and moves to its next offer, then the upstream substituter (there is no
    /// same-provider retry). This closes the startup fail-open window where the bound previously
    /// fell back silently to the transport's (yamux) substream limits.
    ///
    /// A `None` count ceiling on a WIRED gate ([`ServeCountAcquire::Unbounded`]) is a DIFFERENT case: a
    /// gate is installed but carries no `max_concurrent_serves` (every Memory-only test gate). That
    /// spawns with no permit, bounded by the in-flight-byte ceiling + Bao pool, exactly as before — a
    /// production serving gate always has the count ceiling wired ([`Libp2pServer::set_serve_concurrency`]).
    pub(crate) fn admit_accepted_stream(gate: Option<Arc<ServeGate>>) -> StreamAdmission {
        match gate {
            // No serve gate installed: fail CLOSED (decline + drop), never spawn an unbounded serve
            // task the profile count ceiling cannot bound.
            None => StreamAdmission::Decline {
                cause: DeclineCause::NoServeGate,
            },
            Some(gate) => match gate.try_acquire_serve_count() {
                ServeCountAcquire::Unbounded => StreamAdmission::Spawn { gate, permit: None },
                ServeCountAcquire::Admitted(permit) => StreamAdmission::Spawn {
                    gate,
                    permit: Some(permit),
                },
                ServeCountAcquire::Full => StreamAdmission::Decline {
                    cause: DeclineCause::CeilingFull,
                },
            },
        }
    }

    /// The SHARED admission policy for one inbound request. THE DECLARED SIZE IS CHECKED
    /// BEFORE ANY BYTES ARE PRODUCED (task-72 GAP-1): a request over budget costs a plan
    /// lookup, not an allocation. Applies the stop / unknown / too-large / in-flight-ceiling
    /// gates and, on admission, RESERVES `declared` bytes against the in-flight ceiling,
    /// returning the plan together with the [`InflightReservation`] guard that OWNS the
    /// release. `Err` carries the immediate non-admit response (nothing reserved). Runs on
    /// the poll loop ([`Self::admit`]) or the synchronous test path ([`Self::respond`]).
    ///
    /// RESERVE-AND-GUARD ARE ATOMIC AT ADMIT (TASK-193, DEEP-gate fix): the guard is built
    /// HERE, synchronously, the instant the CAS reserve succeeds - never later inside an
    /// async body. So whatever the caller does with the returned guard (drop it, or move it
    /// into a production future that is then dropped before its first poll), the reserve is
    /// always paired with exactly one release; an abandoned request can never leak capacity.
    fn admit_plan(
        &self,
        content: &Blake3Digest,
    ) -> Result<(NarSupplyPlan, InflightReservation), NarResponse> {
        if !self.active.load(Ordering::Acquire) {
            self.refused_stopped.fetch_add(1, Ordering::Relaxed);
            return Err(NarResponse::NotHeld);
        }
        let Some(plan) = self.supplier.plan(content) else {
            self.declined_unknown.fetch_add(1, Ordering::Relaxed);
            return Err(NarResponse::NotHeld);
        };
        let declared = plan.declared_size();
        if declared > self.budget.max_nar_bytes_uncompressed_nar {
            self.declined_too_large.fetch_add(1, Ordering::Relaxed);
            return Err(NarResponse::Declined(DeclineReason::TooLarge));
        }
        // TASK-299: the node-wide EGRESS (upload-rate) shaper. Consulted AFTER the known-content
        // and per-NAR-size gates (so an unknown key is NotHeld and an over-size NAR is TooLarge,
        // never masked as an egress decline) and BEFORE reserving in-flight bytes (so a serve we
        // are going to decline reserves nothing). Once this window's compressed-wire egress budget
        // is spent, further serves are DECLINED (coalesced `Busy`, nothing produced) to bound
        // uplink saturation; the ACTUAL octets are charged by the response writer as they are sent.
        if let Some(shaper) = &self.upload_shaper
            && !shaper.admit_upload()
        {
            self.refused_upload_rate.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(
                target: "serve_decline",
                %content,
                declared,
                bound = "upload_rate",
                "libp2p serve: declined Busy - this window's upload-rate budget is spent"
            );
            return Err(NarResponse::Declined(DeclineReason::Busy));
        }
        // Reserve against the in-flight ceiling with a CAS loop (TASK-193). Before this
        // task, production was inline and every admit was serialized on the swarm worker,
        // so a plain load-then-add was safe and the ceiling was effectively vestigial.
        // Now a Process reservation is HELD ACROSS an off-loop await and RELEASED from the
        // producing task, so releases race admits: the compare-exchange makes the reserve
        // correct under a concurrent release (and even a concurrent admit), so two admits
        // can never both pass and blow past the ceiling.
        loop {
            let held = self.inflight_bytes.load(Ordering::Acquire);
            let Some(want) = held.checked_add(declared) else {
                self.declined_busy.fetch_add(1, Ordering::Relaxed);
                return Err(NarResponse::Declined(DeclineReason::Busy));
            };
            if want > self.budget.max_inflight_bytes_uncompressed_nar {
                self.declined_busy.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(
                    target: "serve_decline",
                    %content,
                    declared,
                    inflight = held,
                    bound = "inflight_bytes",
                    "libp2p serve: declined Busy - in-flight byte ceiling full"
                );
                return Err(NarResponse::Declined(DeclineReason::Busy));
            }
            if self
                .inflight_bytes
                .compare_exchange_weak(held, want, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                break;
            }
        }
        // TASK-303: the CONCURRENT-SERVE COUNT ceiling is NO LONGER reserved here. It moved UP to
        // the accept loop ([`ServeGate::try_acquire_serve_count`], acquired BEFORE the per-stream
        // serve task is spawned and HELD through admission+serve), so the same `n` also bounds
        // PRE-admission accepted streams (a peer that opens a stream but never sends an admissible
        // request), not just parsed+admitted serves. Keeping the reserve here too would double-count
        // an admitted serve against the shared counter and halve the effective ceiling; `admit_plan`
        // therefore reserves ONLY the in-flight BYTE ceiling and the count permit rides separately
        // from accept-time. (Was a CAS on `inflight_serves` in TASK-120 AC#3.)
        //
        // The byte reserve is now taken; bind its release to a guard in the SAME synchronous step,
        // so there is no window in which an increment exists without an owning guard.
        let reservation = InflightReservation {
            inflight: Arc::clone(&self.inflight_bytes),
            declared,
        };
        Ok((plan, reservation))
    }

    /// Produce an admitted plan INLINE (the Memory fast path / the synchronous test path).
    /// Does NOT count it as served: the async path records success only after clean response
    /// close, while [`respond`](Self::respond) records delivery to its synchronous caller.
    /// Does NOT touch the reservation (the caller releases it). A
    /// [`NarSource::Process`] reaching here is `Declined(SupplyFailed)` - the sync
    /// [`NarSupplyPlan::produce`] refuses to run a supervised process on the poll thread.
    fn finish_inline(&self, plan: NarSupplyPlan, content: &Blake3Digest) -> NarResponse {
        match plan.produce() {
            Ok(bytes) => NarResponse::Nar(bytes),
            Err(why) => {
                tracing::warn!(%content, %why, "libp2p serve: supplier failed to produce NAR inline");
                self.declined_supply_failed.fetch_add(1, Ordering::Relaxed);
                NarResponse::Declined(DeclineReason::SupplyFailed)
            }
        }
    }

    /// Admit and answer one inbound request on the SYNCHRONOUS path. Kept for the
    /// in-memory/inline case and the unit tests; a [`NarSource::Process`] reaching here is
    /// `Declined(SupplyFailed)` (the RED path) because [`NarSupplyPlan::produce`] cannot run
    /// a supervised process - the swarm worker routes Process sources through
    /// [`Self::admit`] and the v4 two-pass serve path instead (TASK-193).
    pub fn respond(&self, content: &Blake3Digest) -> NarResponse {
        let (plan, _reservation) = match self.admit_plan(content) {
            Ok(admitted) => admitted,
            Err(immediate) => return immediate,
        };
        // `_reservation` releases when it drops at the end of this call, after the inline
        // production - the reserve/release pairing the async path gets from the guard too.
        let response = self.finish_inline(plan, content);
        if matches!(&response, NarResponse::Nar(_)) {
            self.admitted.fetch_add(1, Ordering::Relaxed);
        }
        response
    }

    /// Catalog probes can stat a slow store mount. A timed-out or cancelled
    /// request aborts queued work, but an already-running syscall still owns
    /// its slot until it exits, even across a gate replacement.
    async fn admit_before(
        self: &Arc<Self>,
        content: Blake3Digest,
        deadline: tokio::time::Instant,
        permit: Option<Arc<ServeCountPermit>>,
    ) -> Option<Serve> {
        if !self.supplier.plan_may_block() {
            return Some(self.admit(&content));
        }
        let gate = Arc::clone(self);
        store_work_before(deadline, permit, move || gate.admit(&content))
            .await?
            .ok()
    }

    /// Admit one inbound request, deciding WHERE its bytes are
    /// produced (TASK-193). A [`NarSource::Memory`] is produced inline on the spot
    /// ([`Serve::Now`]); a [`NarSource::Process`] (store-dump / raw-NAR helper) is admitted
    /// and its reservation HELD for OFF-loop supervised production ([`Serve::OffLoop`]); a
    /// [`NarSource::StorePath`] likewise goes [`Serve::OffLoop`], where the serve task
    /// walks it on a `spawn_blocking` worker. In every non-Memory case the poll loop is
    /// never blocked on production. A non-admit (stopped /
    /// unknown / over-budget) is an immediate [`Serve::Now`].
    pub(crate) fn admit(&self, content: &Blake3Digest) -> Serve {
        let (plan, reservation) = match self.admit_plan(content) {
            Ok(admitted) => admitted,
            // A non-admit reserved NOTHING (stopped / unknown / too-large / busy), so it
            // carries no reservation to release.
            Err(immediate) => {
                return Serve::Now {
                    response: immediate,
                    reservation: None,
                };
            }
        };
        if plan.requires_supervised_production() {
            // A supervised (Process) source is the amplification surface (it re-runs the expensive
            // regenerate on THIS request; nothing held at rest, no produced-byte cache). The
            // per-authenticated-PeerId amplification charge is NOT taken here on the poll loop:
            // it is taken in `serve_stream` AFTER codec negotiation succeeds, so a request that
            // does NO regenerate work (e.g. an accept=0 no-common-codec decline) consumes NO
            // budget - critically not the shared GLOBAL window (TASK-297 HIGH-2). Hand the guard to
            // the caller INSIDE the outcome: the per-stream serve task moves it into the production
            // future, so the reserve is released whenever that future is dropped - including before
            // its first poll (the DEEP-gate pre-first-poll leak).
            Serve::OffLoop { plan, reservation }
        } else {
            // Memory produced inline; the reserve is HANDED BACK (not dropped here) so
            // `serve_stream` holds it THROUGH the response write, exactly as the Process path
            // does. The in-flight ceiling must bound concurrent Memory serve writes too - a
            // consumer that never reads must not park a reservation-free blocked write and so
            // bypass the ceiling (codex DEEP-gate finding).
            let response = self.finish_inline(plan, content);
            Serve::Now {
                response,
                reservation: Some(reservation),
            }
        }
    }

    /// Build the [`PreSpawnGate`] that CHARGES the per-authenticated-PeerId regenerate AMPLIFICATION
    /// budget for ONE `/nar` serve of `declared_size` uncompressed NAR bytes (TASK-297). The returned
    /// gate is threaded down to [`prepare_process_outboard`] and consulted by the process supervisor
    /// ATOMICALLY with the actual `Command::spawn` (HIGH-A): under the launch mutex, AFTER the
    /// cancel-before-spawn check and BEFORE the spawn. The gate returns `true` to ADMIT the spawn
    /// (charging up to 2 passes: [`SERVE_DUMP_PASSES`] executions of `declared_size` bytes each -
    /// the worst-case ceiling, not refunded if a cancel does fewer) or
    /// `false` to DECLINE (over the per-peer/global cap), in which case it sets `declined` so the
    /// caller can surface a coalesced `Busy` instead of a supply error. Because the charge lands in
    /// the SAME critical section as the spawn, a cancel-before-spawn never reaches the gate (charges
    /// nothing) and an admitted charge is observed if and only if the OS process is created; the
    /// charge is NEVER refunded thereafter. When no budget was wired (`derive_admission == None`, e.g.
    /// a Memory-only test server) this returns `None`, so the supervisor spawns unconditionally -
    /// exactly the pre-TASK-297 behaviour.
    pub(crate) fn serve_regenerate_pre_spawn_gate(
        &self,
        peer: &PeerId,
        declared_size: u64,
        declined: &Arc<AtomicBool>,
    ) -> Option<PreSpawnGate> {
        let admission = self.derive_admission.clone()?;
        let peer = *peer;
        // The two passes each read/hash the whole NAR, so the honest byte charge is
        // SERVE_DUMP_PASSES * declared_size (fail-closed on overflow: a saturating product at
        // u64::MAX is over any real cap and refuses). ServeBudget's per-NAR ceiling (<=256 MiB by
        // default) has already bounded declared_size in `admit_plan`, so this does not overflow in
        // practice; the saturating guard is belt-and-braces.
        let nar_bytes = declared_size.saturating_mul(SERVE_DUMP_PASSES as u64);
        let declined = Arc::clone(declined);
        Some(Box::new(move || {
            if admission.charge_regenerate(&peer, nar_bytes, SERVE_DUMP_PASSES) {
                true
            } else {
                declined.store(true, Ordering::Release);
                false
            }
        }))
    }

    /// The amplification charge for ONE in-process regeneration - the
    /// [`NarSource::StorePath`] serve path's blocking dump. Same seam and same
    /// charge-at-the-point-of-work rule as [`Self::serve_regenerate_pre_spawn_gate`], but the
    /// walk serialises the NAR exactly ONCE (the bytes are reused for proof and body), so the
    /// honest charge is `declared_size` bytes and ONE dump execution - never the two-pass
    /// `SERVE_DUMP_PASSES` ceiling. `None` when no budget is wired: the dump runs uncharged,
    /// exactly as an unwired budget lets a Process source spawn unconditionally.
    pub(crate) fn serve_in_process_dump_charge(
        &self,
        peer: &PeerId,
        declared_size: u64,
    ) -> Option<PreSpawnGate> {
        let admission = self.derive_admission.clone()?;
        let peer = *peer;
        Some(Box::new(move || {
            admission.charge_regenerate(&peer, declared_size, 1)
        }))
    }

    /// The serve exchange deadline (`ServeBudget::max_serve_duration`): bounds both process
    /// passes AND the serve-side request read / response
    /// write ([`serve_stream_with_permit`]), so no phase of an inbound serve can hang unbounded.
    pub(crate) fn max_serve_duration(&self) -> Duration {
        self.budget.max_serve_duration
    }
}

/// Where an admitted inbound serve request's bytes are produced (TASK-193): the poll-loop
/// decision returned by [`ServeGate::admit`].
pub(crate) enum Serve {
    /// Answer NOW (on the per-stream serve task): either a non-admit (NotHeld / Declined,
    /// `reservation: None` - nothing was reserved) or an inline Memory NAR produced on the
    /// spot (`reservation: Some`, the in-flight reserve that [`serve_stream_with_permit`] must hold
    /// THROUGH the response write so the ceiling bounds concurrent Memory serve writes exactly
    /// as it bounds Process ones - a never-reading consumer must not park a reservation-free
    /// blocked write).
    Now {
        response: NarResponse,
        reservation: Option<InflightReservation>,
    },
    /// An admitted plan whose production is BLOCKING and must run OFF the poll loop: a
    /// [`NarSource::Process`] through v4's two-pass path, or a
    /// [`NarSource::StorePath`] walk on a `spawn_blocking` worker (`serve_stream` picks
    /// the branch). Carries the [`InflightReservation`] guard that OWNS
    /// the reserve's release: the swarm worker moves it into the production future, so
    /// dropping that future - at any point, including before its first poll - releases it.
    OffLoop {
        plan: NarSupplyPlan,
        reservation: InflightReservation,
    },
}

/// A RAII reservation against a [`ServeGate`]'s in-flight ceiling. Constructed synchronously
/// by [`ServeGate::admit`] the instant the CAS reserve succeeds, holding a direct handle to
/// the shared counter (NOT a back-reference to the gate), and released when this guard drops.
///
/// It is deliberately handed to the caller AT ADMIT and moved into the production future, so
/// the reserve is released on the guard's drop whatever happens to that future - normal
/// completion, a mid-await cancellation, OR a drop BEFORE the future's first poll (a peer
/// that abandons the request instantly). A guard built inside the async body would miss that
/// last case and permanently leak the reserve, wedging the serve gate (TASK-193 DEEP gate).
pub(crate) struct InflightReservation {
    inflight: Arc<AtomicU64>,
    declared: u64,
}

impl Drop for InflightReservation {
    fn drop(&mut self) {
        self.inflight.fetch_sub(self.declared, Ordering::AcqRel);
    }
}

/// The outcome of [`ServeGate::try_acquire_serve_count`] at the accept loop (TASK-303).
pub(crate) enum ServeCountAcquire {
    /// No count ceiling wired on this gate (`max_concurrent_serves == None`): every Memory-only
    /// test gate and the count-unbounded path. The stream is spawned with NO permit — bounded only
    /// by the in-flight-BYTE ceiling + Bao pool, exactly as before TASK-303.
    Unbounded,
    /// A slot was reserved against the shared in-flight-serve counter; the returned
    /// [`ServeCountPermit`] holds it until the serve task drops.
    Admitted(ServeCountPermit),
    /// The `n`-serve ceiling is already full: this accepted stream is DECLINED (not spawned).
    Full,
}

/// One map per accept loop, spanning gate replacements and all connections.
/// Only identities with a live global permit occupy a map entry.
#[derive(Default, Clone)]
pub(crate) struct PeerServeCounts(Arc<std::sync::Mutex<std::collections::HashMap<PeerId, u64>>>);

impl PeerServeCounts {
    pub(crate) fn admit(&self, gate: Option<Arc<ServeGate>>, peer: PeerId) -> StreamAdmission {
        let mut admission = ServeGate::admit_accepted_stream(gate);
        if let StreamAdmission::Spawn {
            gate,
            permit: Some(permit),
        } = &mut admission
        {
            // Share a 64-slot provider equally between two busy clients.
            // Smaller ceilings still allow one normal 25-download Nix batch,
            // subject to the global cap already checked above.
            let max = gate.max_concurrent_serves.expect("bounded count permit");
            let per_peer = max.div_ceil(2).max(25);
            let mut active = self.0.lock().expect("peer serve counts poisoned");
            let count = active.entry(peer).or_default();
            if *count >= per_peer {
                gate.declined_concurrency.fetch_add(1, Ordering::Relaxed);
                return StreamAdmission::Decline {
                    cause: DeclineCause::CeilingFull,
                };
            }
            *count += 1;
            permit.peer = Some((self.clone(), peer));
        }
        admission
    }
}

/// A RAII reservation against a [`ServeGate`]'s CONCURRENT-SERVE COUNT ceiling (TASK-303).
/// Acquired at the ACCEPT loop — BEFORE the per-stream serve task is spawned and BEFORE the
/// request digest is read — and held through the WHOLE serve, so the `n` ceiling bounds
/// pre-admission accepted streams as well as parsed+admitted serves. Holds a direct handle to the
/// SERVER-owned shared counter (NOT a back-reference to the gate), and decrements it on drop.
///
/// Moved into the spawned serve future, so the slot is released on drop whatever happens to that
/// future — normal completion, a mid-await cancellation, OR a drop BEFORE the future's first poll
/// (a peer that opens a stream then abandons it instantly). The same reserve-and-guard-at-acquire
/// discipline [`InflightReservation`] uses for the byte ceiling, so a slot can never leak.
pub(crate) struct ServeCountPermit {
    serves: Arc<AtomicU64>,
    peer: Option<(PeerServeCounts, PeerId)>,
}

impl Drop for ServeCountPermit {
    fn drop(&mut self) {
        if let Some((counts, peer)) = &self.peer {
            let mut active = counts.0.lock().expect("peer serve counts poisoned");
            let count = active.get_mut(peer).expect("live peer permit");
            *count -= 1;
            if *count == 0 {
                active.remove(peer);
            }
        }
        self.serves.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The accept-loop admission decision for ONE inbound /nar stream (TASK-303), computed BEFORE the
/// per-stream serve task is spawned. Returned by [`ServeGate::admit_accepted_stream`].
pub(crate) enum StreamAdmission {
    /// Spawn the per-stream serve task against `gate`, moving `permit` (the count reservation,
    /// `None` when no count ceiling is wired) into it so the slot is held through the serve.
    Spawn {
        gate: Arc<ServeGate>,
        permit: Option<ServeCountPermit>,
    },
    /// DROP this accepted stream rather than spawn a serve task. Two causes, both fail-closed: the
    /// concurrent-serve COUNT ceiling is already full (a peer flooding pre-admission streams cannot
    /// exceed the operator-declared `n`), OR no serve gate is installed yet (HIGH#1 — the count
    /// ceiling lives on the gate, so a missing gate cannot bound a spawned task; declining is the only
    /// bounded choice). Bounded, never unconditionally spawned. `cause` says which, so the accept
    /// loop logs the real reason (TASK-315).
    Decline { cause: DeclineCause },
}

/// Why the accept loop dropped an inbound /nar stream ([`StreamAdmission::Decline`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeclineCause {
    /// No serve gate is installed: a never-serving node (consume-only, leech, mDNS-only), the
    /// window before the gate installs, or after teardown. Normal on such nodes, and any peer can
    /// trigger it, so it is not an overload signal.
    NoServeGate,
    /// The concurrent-serve count ceiling (`concurrent_serves_count`) is full.
    CeilingFull,
}

#[cfg(test)]
pub(crate) use tests::captured_request;

#[cfg(test)]
mod tests {
    use super::*;
    use peer_fabric::{ACCEPT_RAW_AND_ZSTD, DEFAULT_ZSTD_LEVEL};
    use std::time::Duration;

    fn budget(max_nar: u64, max_inflight: u64) -> ServeBudget {
        ServeBudget {
            max_nar_bytes_uncompressed_nar: max_nar,
            max_inflight_bytes_uncompressed_nar: max_inflight,
            max_serve_duration: Duration::from_secs(120),
        }
    }

    #[tokio::test]
    async fn security_sec85_one_trailing_byte_terminates_request() {
        // Finite, always ready input makes the old drain loop fail without hanging CI.
        let mut tail = futures::io::Cursor::new(vec![1; 65536]);
        consumer_hung_up(&mut tail).await;
        assert_eq!(tail.position(), 1, "unexpected request bytes were drained");
        consumer_hung_up(&mut futures::io::Cursor::new(Vec::<u8>::new())).await;
    }

    // The test runner supplies both the seed and the case budget. All live
    // partial headers are polled at the same virtual instant, so one tick
    // past the five-second deadline must release the entire cohort.
    proptest::proptest! {
        #[test]
        #[ignore = "run via scripts/resource-lifecycle.sh"]
        fn resource_lifecycle_streams(
            steps in proptest::collection::vec((0u8..6, 0usize..3, 1usize..35), 1..48)
        ) {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_time().start_paused(true).build().unwrap();
            rt.block_on(async move {
                let peers = [PeerId::random(), PeerId::random(), PeerId::random()];
                let total = Arc::new(AtomicU64::new(0));
                let counts = PeerServeCounts::default();
                let new_gate = || Arc::new(ServeGate::new(
                    budget(1024, 4096),
                    Arc::new(MemoryNarSupplier::new([b"unused".to_vec()])),
                    TaskSupervisorHandle::disconnected(),
                ).with_serve_concurrency(32, total.clone()));
                let mut gate = new_gate();
                let mut live: Vec<(usize, futures::future::LocalBoxFuture<'static, ()>)> = Vec::new();
                // Force peer saturation then global saturation before generated churn.
                for (action, index, n) in [(0, 0, 26), (0, 1, 8)]
                    .into_iter().chain(steps).chain([(2, 0, 1)])
                {
                    let peer = peers[index];
                    match action {
                        0 | 1 | 5 => for _ in 0..n {
                            let allowed = live.len() < 32 && live.iter().filter(|(i, _)| *i == index).count() < 25;
                            let admission = counts.admit(Some(gate.clone()), peer);
                            let StreamAdmission::Spawn { gate, permit: Some(permit) } = admission else {
                                assert!(!allowed, "retry lost capacity");
                                continue;
                            };
                            assert!(allowed, "exceeded peer or global budget");
                            let permit = Some(Arc::new(permit));
                            if action == 5 {
                                // EOF before the digest is complete.
                                let stream = futures::io::Cursor::new(Vec::<u8>::new());
                                serve_stream_with_permit(stream, gate, peer, permit).await;
                            } else {
                                let (stream, _) = captured_request(b"unused", true);
                                let mut task = Box::pin(serve_stream_with_permit(stream, gate, peer, permit));
                                if action == 0 {
                                    assert!(futures::poll!(&mut task).is_pending());
                                    live.push((index, task));
                                }
                                // Otherwise cancel before the first poll.
                            }
                        },
                        2 => {
                            tokio::time::advance(Duration::from_secs(6)).await;
                            for (_, mut task) in live.drain(..) {
                                assert!(futures::poll!(&mut task).is_ready(), "expired stream still live");
                            }
                        }
                        3 => {
                            for _ in 0..n.min(live.len()) {
                                drop(live.swap_remove(index % live.len()));
                            }
                        }
                        _ => gate = new_gate(),
                    }
                    assert_eq!(total.load(Ordering::Acquire), live.len() as u64, "serve reservation mismatch");
                    let actual = counts.0.lock().unwrap();
                    for (i, id) in peers.iter().enumerate() {
                        let expected = live.iter().filter(|(j, _)| *j == i).count() as u64;
                        assert_eq!(actual.get(id).copied().unwrap_or_default(), expected);
                    }
                    if live.is_empty() {
                        assert!(actual.is_empty());
                    }
                }
            });
        }
    }

    #[test]
    fn security_sec64_gate_replacement_preserves_peer_and_global_limits() {
        let total = Arc::new(AtomicU64::new(0));
        let gate = || {
            Arc::new(
                ServeGate::new(
                    budget(1024, 4096),
                    Arc::new(MemoryNarSupplier::new([b"unused".to_vec()])),
                    TaskSupervisorHandle::disconnected(),
                )
                .with_serve_concurrency(64, total.clone()),
            )
        };
        let first = gate();
        let next = gate();
        let counts = PeerServeCounts::default();
        let a = PeerId::random();
        let b = PeerId::random();
        let mut held = Vec::new();
        for _ in 0..32 {
            held.push(counts.admit(Some(first.clone()), a));
        }
        assert_eq!(total.load(Ordering::Acquire), 32);
        assert!(matches!(
            counts.admit(Some(next.clone()), a),
            StreamAdmission::Decline { .. }
        ));
        for _ in 0..32 {
            held.push(counts.admit(Some(next.clone()), b));
        }
        assert_eq!(total.load(Ordering::Acquire), 64);
        assert!(matches!(
            counts.admit(Some(next.clone()), PeerId::random()),
            StreamAdmission::Decline { .. }
        ));
        drop(held);
        assert_eq!(total.load(Ordering::Acquire), 0);
        assert!(counts.0.lock().unwrap().is_empty());
        assert!(matches!(
            counts.admit(Some(next), a),
            StreamAdmission::Spawn { .. }
        ));
    }

    #[tokio::test]
    async fn security_sec64_partial_request_expires_before_download_deadline() {
        let gate = Arc::new(ServeGate::new(
            budget(1024, 4096),
            Arc::new(MemoryNarSupplier::new([b"unused".to_vec()])),
            TaskSupervisorHandle::disconnected(),
        ));
        let (stream, _) = captured_request(b"unused", true);
        tokio::time::timeout(
            Duration::from_secs(8),
            serve_stream(stream, gate, test_peer()),
        )
        .await
        .expect("partial header held a slot for the full download deadline");
    }

    /// A fixed authenticated remote id for the serve-side tests. These gates wire no
    /// [`ServeDeriveAdmission`], so the per-peer amplification budget never fires here; the
    /// identity only satisfies `serve_stream`/`admit`'s signature. TASK-297's biting per-peer
    /// oracle lives in `tests/nar_transport.rs` (a real two-node fetch flood).
    fn test_peer() -> PeerId {
        libp2p::identity::Keypair::ed25519_from_bytes([7u8; 32])
            .expect("ed25519 test keypair")
            .public()
            .to_peer_id()
    }

    /// A charge-counting [`ServeDeriveAdmission`] (TASK-297 charge-at-spawn): it counts how many times
    /// the gate CHARGED (consulted it at the spawn point) and remembers the last `dumps` charged, and
    /// admits/declines per `admit`. There is no reserve/commit/release lifecycle - a charge is a single
    /// atomic decision, never refunded.
    #[derive(Default)]
    struct AdmissionLog {
        /// How many times `charge_regenerate` was consulted (== spawns admitted-or-declined).
        charges: std::sync::atomic::AtomicU64,
        /// The `dumps` count of the last charge (asserts the two-pass charge).
        last_dumps: std::sync::atomic::AtomicU32,
        /// The `nar_bytes` of the last charge (asserts the byte charge).
        last_bytes: std::sync::atomic::AtomicU64,
    }

    struct CountingAdmission {
        log: Arc<AdmissionLog>,
        admit: bool,
    }

    impl CountingAdmission {
        fn new(admit: bool) -> Self {
            CountingAdmission {
                log: Arc::new(AdmissionLog::default()),
                admit,
            }
        }
        fn charges(&self) -> u64 {
            self.log.charges.load(Ordering::Relaxed)
        }
        fn last_dumps(&self) -> u32 {
            self.log.last_dumps.load(Ordering::Relaxed)
        }
        fn last_bytes(&self) -> u64 {
            self.log.last_bytes.load(Ordering::Relaxed)
        }
    }

    impl ServeDeriveAdmission for CountingAdmission {
        fn charge_regenerate(&self, _peer: &PeerId, nar_bytes: u64, dumps: u32) -> bool {
            self.log.charges.fetch_add(1, Ordering::Relaxed);
            self.log.last_dumps.store(dumps, Ordering::Relaxed);
            self.log.last_bytes.store(nar_bytes, Ordering::Relaxed);
            self.admit
        }
    }

    /// A controllable [`ServeUploadShaper`] (TASK-299) for the egress-shaper oracles: `admit_upload`
    /// returns a fixed flag (window has budget / is spent) and `charge_wire_octets` accumulates the
    /// ACTUAL octets it was handed, so a test can assert both the DECLINE decision and the CHARGE.
    struct CountingUploadShaper {
        admit: bool,
        charged: AtomicU64,
    }

    impl CountingUploadShaper {
        fn new(admit: bool) -> Self {
            CountingUploadShaper {
                admit,
                charged: AtomicU64::new(0),
            }
        }
        fn charged(&self) -> u64 {
            self.charged.load(Ordering::Relaxed)
        }
    }

    impl ServeUploadShaper for CountingUploadShaper {
        fn admit_upload(&self) -> bool {
            self.admit
        }
        fn charge_wire_octets(&self, octets: u64) {
            self.charged.fetch_add(octets, Ordering::Relaxed);
        }
    }

    /// A minimal collecting [`AsyncWrite`] sink for the [`ShapingWriter`] charge oracle: it accepts
    /// every byte (`Poll::Ready(Ok(len))`) and keeps them, so the test can compare charged octets to
    /// bytes actually written.
    struct CollectWriter(Vec<u8>);

    impl AsyncWrite for CollectWriter {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<io::Result<usize>> {
            self.0.extend_from_slice(buf);
            std::task::Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// A SHORT-WRITING [`AsyncWrite`] sink: each `poll_write` accepts at most `chunk` bytes, so a
    /// single `write_all` fans out into many partial writes. This is what makes the "charge accepted
    /// `n`, not requested `buf.len()`" property MUTATION-BITEABLE — under `write_all`, charging the
    /// requested length would over-count (100 bytes in 10-byte chunks charges 100+90+…+10 = 550),
    /// while charging accepted `n` charges exactly 100.
    struct ShortWriter {
        written: usize,
        chunk: usize,
    }

    impl AsyncWrite for ShortWriter {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<io::Result<usize>> {
            let n = buf.len().min(self.chunk);
            self.written += n;
            std::task::Poll::Ready(Ok(n))
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// TASK-299 BITE (short writes charge ACCEPTED octets, not requested): with a sink that accepts
    /// only 10 bytes per `poll_write`, `write_all` of 100 bytes must charge exactly 100 (the sum of
    /// accepted `n`s), never 550 (the sum of requested `buf.len()`s across the retried calls).
    ///
    /// MUTATION-PROVEN: change `ShapingWriter::poll_write` to charge `buf.len()` instead of the
    /// accepted `n` and this reddens (charged becomes 550), while the always-accept `CollectWriter`
    /// test would NOT catch it.
    #[tokio::test]
    async fn shaping_writer_charges_accepted_not_requested_on_short_writes() {
        use futures::AsyncWriteExt;
        let shaper = Arc::new(CountingUploadShaper::new(true));
        let mut w = ShapingWriter::new(
            ShortWriter {
                written: 0,
                chunk: 10,
            },
            Some(Arc::clone(&shaper) as Arc<dyn ServeUploadShaper>),
        );
        w.write_all(&[0u8; 100]).await.unwrap();
        assert_eq!(
            w.inner.written, 100,
            "the sink received every byte via retries"
        );
        assert_eq!(
            shaper.charged(),
            100,
            "charge the ACCEPTED octets (sum of n), never the requested length (which would be 550)"
        );
    }

    /// TASK-299 BITE (decline attributed to the upload-rate boundary): when the node-wide egress
    /// window is SPENT (`admit_upload == false`), an otherwise-serveable held NAR is DECLINED with a
    /// coalesced `Busy` and the refusal is counted as `refused_upload_rate` — NOT `admitted`, NOT
    /// `declined_busy` (the inflight ceiling), NOT a supply error. The control gate (window has
    /// budget) serves the SAME request, so this is a clean negative control at the shaper boundary.
    ///
    /// MUTATION-PROVEN: delete the `upload_shaper` decline branch in `admit_plan` (always admit) and
    /// the spent-window case below is SERVED instead of declined — reddening both the `Declined`
    /// match and the `refused_upload_rate == 1` assertion. Neuter `admit_upload` to always-true and
    /// the same reddens.
    #[test]
    fn upload_shaper_declines_a_serve_when_the_window_is_spent() {
        let nar = b"a small raw nar for the egress shaper".to_vec();
        let content = Blake3Digest::from_raw_nar(&nar);

        // Window SPENT: the serve is declined and attributed to the upload-rate bound.
        let spent = memory_gate(Arc::new(MemoryNarSupplier::new([nar.clone()])))
            .with_upload_shaper(Arc::new(CountingUploadShaper::new(false)));
        match spent.respond(&content) {
            NarResponse::Declined(DeclineReason::Busy) => {}
            other => panic!("a spent upload window must decline with Busy, got {other:?}"),
        }
        let c = spent.counters();
        assert_eq!(
            c.refused_upload_rate, 1,
            "the decline is attributed to upload-rate"
        );
        assert_eq!(c.admitted, 0, "nothing was served");
        assert_eq!(c.declined_busy, 0, "not the inflight-ceiling bound");

        // NEGATIVE CONTROL — window HAS budget: the SAME request is served, nothing attributed to
        // the upload-rate bound. Proves the decline above is caused by the shaper, not the request.
        let has_budget = memory_gate(Arc::new(MemoryNarSupplier::new([nar.clone()])))
            .with_upload_shaper(Arc::new(CountingUploadShaper::new(true)));
        assert!(matches!(has_budget.respond(&content), NarResponse::Nar(_)));
        assert_eq!(has_budget.counters().refused_upload_rate, 0);
        assert_eq!(has_budget.counters().admitted, 1);
    }

    /// TASK-299 BITE (the shaper charges ACTUAL wire octets): `ShapingWriter` charges the shaper
    /// exactly the octets the inner transport accepts, on every write, and is a transparent
    /// pass-through when no shaper is wired.
    ///
    /// MUTATION-PROVEN: drop the `charge_wire_octets` call in `ShapingWriter::poll_write` and the
    /// `charged() == 150` assertion reddens (the window would never fill, so the decline above could
    /// never trigger on a real ledger).
    #[tokio::test]
    async fn shaping_writer_charges_the_actual_octets_written() {
        use futures::AsyncWriteExt;
        let shaper = Arc::new(CountingUploadShaper::new(true));
        let mut w = ShapingWriter::new(
            CollectWriter(Vec::new()),
            Some(Arc::clone(&shaper) as Arc<dyn ServeUploadShaper>),
        );
        w.write_all(&[0u8; 100]).await.unwrap();
        w.write_all(&[1u8; 50]).await.unwrap();
        assert_eq!(
            shaper.charged(),
            150,
            "charged == the octets actually written"
        );

        // No shaper: transparent pass-through (the writer still collects, nothing charged anywhere).
        let mut plain = ShapingWriter::new(CollectWriter(Vec::new()), None);
        plain.write_all(&[7u8; 77]).await.unwrap();
        assert_eq!(plain.inner.0.len(), 77);
    }

    /// TASK-303 BITE (the concurrent-serve COUNT ceiling is real, and attributed): the count is now
    /// reserved by [`ServeGate::try_acquire_serve_count`] at the ACCEPT loop (moved OUT of
    /// `admit_plan`), so this drives that acquire directly. With a gate wired `.with_serve_concurrency(N)`
    /// the first N acquires return `Admitted` and hold their permits, and the `N+1`th returns `Full` —
    /// attributed to `declined_concurrency`, with `declined_busy` (the in-flight-BYTE ceiling) UNTOUCHED
    /// (the count acquire reserves no bytes). Freeing a permit re-admits. A NEGATIVE CONTROL with NO
    /// concurrency cap returns `Unbounded` every time, proving the decline is the count ceiling.
    ///
    /// MUTATION-PROVEN: make `try_acquire_serve_count` always return `Admitted` (delete the
    /// `want > max` check) and the `N+1`th ADMITS instead of returning `Full` — reddening both the
    /// `Full` match and `declined_concurrency == 1`.
    #[test]
    fn serve_concurrency_semaphore_declines_the_n_plus_first_serve() {
        let nar = b"a small raw nar for the concurrent-serve count bound".to_vec();
        const N: u64 = 3;
        // 1 GiB per-NAR / 1 TiB in-flight: the byte ceiling is untouched by the count acquire, so a
        // decline can ONLY come from the COUNT gate.
        let gate = ServeGate::new(
            budget(1 << 30, 1 << 40),
            Arc::new(MemoryNarSupplier::new([nar.clone()])),
            TaskSupervisorHandle::disconnected(),
        )
        .with_serve_concurrency(N, Arc::new(AtomicU64::new(0)));
        // Hold N permits IN FLIGHT (do not drop them): fills the concurrency budget.
        let mut held = Vec::new();
        for i in 0..N {
            match gate.try_acquire_serve_count() {
                ServeCountAcquire::Admitted(permit) => held.push(permit),
                ServeCountAcquire::Full => {
                    panic!("serve {i} within the concurrency budget must admit")
                }
                ServeCountAcquire::Unbounded => panic!("a wired gate must not be Unbounded"),
            }
        }
        // The N+1th is DECLINED (`Full`), attributed to the COUNT ceiling (not the byte ceiling).
        match gate.try_acquire_serve_count() {
            ServeCountAcquire::Full => {}
            ServeCountAcquire::Admitted(_) => {
                panic!("the N+1th concurrent serve must be declined, but it admitted")
            }
            ServeCountAcquire::Unbounded => panic!("a wired gate must not be Unbounded"),
        }
        let c = gate.counters();
        assert_eq!(
            c.declined_concurrency, 1,
            "the decline is attributed to the concurrent-serve COUNT"
        );
        assert_eq!(
            c.declined_busy, 0,
            "NOT the inflight-byte ceiling (the count acquire reserves no bytes)"
        );
        // Freeing one in-flight slot re-admits (the permit's Drop releases the count).
        held.pop();
        match gate.try_acquire_serve_count() {
            ServeCountAcquire::Admitted(_permit) => {}
            other => panic!(
                "after a slot frees, a serve must admit again, got {}",
                acquire_label(&other)
            ),
        }

        // NEGATIVE CONTROL — NO concurrency cap: every acquire is `Unbounded` (never `Full`), so the
        // decline above is caused by the ceiling, not the acquire path itself.
        let unbounded = ServeGate::new(
            budget(1 << 30, 1 << 40),
            Arc::new(MemoryNarSupplier::new([nar.clone()])),
            TaskSupervisorHandle::disconnected(),
        );
        for i in 0..=N {
            match unbounded.try_acquire_serve_count() {
                ServeCountAcquire::Unbounded => {}
                other => panic!(
                    "without a concurrency cap, serve {i} must be Unbounded, got {}",
                    acquire_label(&other)
                ),
            }
        }
        assert_eq!(
            unbounded.counters().declined_concurrency,
            0,
            "an uncapped gate never declines on the concurrency count"
        );
    }

    /// TASK-303 BITE (codex P2 — the count ceiling holds ACROSS a teardown→re-serve HANDOFF): a
    /// SUCCESSOR serve session that SHARES the server-owned in-flight-serve counter cannot acquire its
    /// own `N` while the predecessor still holds `N` permits. Two gates share ONE counter (as
    /// `Libp2pServer::serve` wires them); the predecessor fills `N`, and the successor's very first
    /// acquire returns `Full` — the combined in-flight total is bounded to `N`, never `2N`.
    ///
    /// MUTATION-PROVEN: give the successor gate its OWN fresh counter (the per-gate bug this fixes) and
    /// the successor acquires a full second `N` — the handoff reaches `2N` and the final assertion
    /// reddens.
    #[test]
    fn serve_concurrency_ceiling_holds_across_session_handoff() {
        let nar = b"a small raw nar for the handoff concurrency bound".to_vec();
        const N: u64 = 3;
        // The SERVER-owned shared counter both sessions reserve against.
        let shared = Arc::new(AtomicU64::new(0));
        let make_gate = || {
            ServeGate::new(
                budget(1 << 30, 1 << 40), // bytes never bite — only the COUNT can decline
                Arc::new(MemoryNarSupplier::new([nar.clone()])),
                TaskSupervisorHandle::disconnected(),
            )
            .with_serve_concurrency(N, Arc::clone(&shared))
        };
        // Predecessor (draining after teardown) still holds N permits.
        let predecessor = make_gate();
        let mut held = Vec::new();
        for _ in 0..N {
            match predecessor.try_acquire_serve_count() {
                ServeCountAcquire::Admitted(permit) => held.push(permit),
                other => panic!("predecessor fills its N, got {}", acquire_label(&other)),
            }
        }
        // Successor session installed during the handoff: its FIRST acquire is declined because the
        // SHARED counter is already at N — the combined bound is N, not 2N.
        let successor = make_gate();
        match successor.try_acquire_serve_count() {
            ServeCountAcquire::Full => {}
            other => panic!(
                "handoff bypass: successor acquired while predecessor holds the full N, got {}",
                acquire_label(&other)
            ),
        }
        assert_eq!(
            shared.load(Ordering::Acquire),
            N,
            "the shared in-flight-serve count is bounded to N across the handoff, never 2N"
        );
        // Predecessor releasing one slot lets the successor acquire exactly one — still bounded to N.
        // HOLD the successor's permit (do not let it drop), else the count would fall back.
        held.pop();
        let _successor_hold = match successor.try_acquire_serve_count() {
            ServeCountAcquire::Admitted(permit) => permit,
            other => panic!(
                "a freed predecessor slot admits one successor serve, got {}",
                acquire_label(&other)
            ),
        };
        assert_eq!(
            shared.load(Ordering::Acquire),
            N,
            "still bounded to N after the handoff swap"
        );
    }

    /// A label for a [`ServeCountAcquire`] outcome in test panic messages (the enum is not `Debug`).
    fn acquire_label(outcome: &ServeCountAcquire) -> &'static str {
        match outcome {
            ServeCountAcquire::Unbounded => "Unbounded",
            ServeCountAcquire::Admitted(_) => "Admitted",
            ServeCountAcquire::Full => "Full",
        }
    }

    /// A serve gate over `supplier` (1 MiB per-NAR / 1 GiB in-flight) with a DISCONNECTED
    /// supervisor: the Memory-only cases below never reach the supervised Process path.
    fn memory_gate(supplier: Arc<dyn Libp2pNarSupplier>) -> ServeGate {
        ServeGate::new(
            budget(1 << 20, 1 << 30),
            supplier,
            TaskSupervisorHandle::disconnected(),
        )
    }

    #[test]
    fn max_response_cap_tracks_the_serve_default() {
        // SSOT tripwire: the unknown-size fetch fallback must equal the authoritative
        // serve per-NAR default, or a default-serving node could advertise a NAR that a
        // cold-start peer refuses before it learns the signed size.
        // If TASK-120 moves the default, this fails until MAX_NAR_RESPONSE_BYTES follows.
        assert_eq!(
            MAX_NAR_RESPONSE_BYTES,
            ServeBudget::default().max_nar_bytes_uncompressed_nar
        );
    }

    #[test]
    fn respond_serves_a_held_nar() {
        let nar = b"a small raw nar".to_vec();
        let content = Blake3Digest::from_raw_nar(&nar);
        let supplier = Arc::new(MemoryNarSupplier::new([nar.clone()]));
        let gate = memory_gate(supplier);
        match gate.respond(&content) {
            NarResponse::Nar(bytes) => assert_eq!(bytes.as_slice(), nar),
            other => panic!("expected Nar, got {other:?}"),
        }
        assert_eq!(gate.counters().admitted, 1);
    }

    #[test]
    fn respond_notheld_for_unknown_digest() {
        let supplier = Arc::new(MemoryNarSupplier::new([b"held".to_vec()]));
        let gate = memory_gate(supplier);
        let unknown = Blake3Digest::from_bytes([0x11; 32]);
        assert!(matches!(gate.respond(&unknown), NarResponse::NotHeld));
        assert_eq!(gate.counters().declined_unknown, 1);
    }

    #[test]
    fn admission_declines_over_per_nar_budget_before_producing() {
        // THE task-72 GAP-1 BITE: a NAR whose DECLARED size is over the per-NAR budget
        // is declined WITHOUT producing. The supplier declares a huge size while holding
        // tiny bytes; the decline must fire on the declared size, not on production.
        let nar = b"tiny".to_vec();
        let content = Blake3Digest::from_raw_nar(&nar);
        let mut supplier = MemoryNarSupplier::new([nar]);
        supplier.set_declared_size(content, 10 * 1024 * 1024); // declares 10 MiB
        let gate = memory_gate(Arc::new(supplier)); // 1 MiB cap
        assert!(matches!(
            gate.respond(&content),
            NarResponse::Declined(DeclineReason::TooLarge)
        ));
        let c = gate.counters();
        assert_eq!(c.declined_too_large, 1);
        assert_eq!(c.admitted, 0, "nothing was produced");
    }

    #[test]
    fn inflight_reservation_overflow_declines_busy_without_wrapping() {
        let nar = vec![0x7a];
        let content = Blake3Digest::from_raw_nar(&nar);
        let gate = ServeGate::new(
            ServeBudget {
                max_nar_bytes_uncompressed_nar: u64::MAX,
                max_inflight_bytes_uncompressed_nar: u64::MAX,
                max_serve_duration: Duration::from_secs(1),
            },
            Arc::new(MemoryNarSupplier::new([nar])),
            TaskSupervisorHandle::disconnected(),
        );
        gate.inflight_bytes.store(u64::MAX, Ordering::Release);

        assert!(matches!(
            gate.respond(&content),
            NarResponse::Declined(DeclineReason::Busy)
        ));
        assert_eq!(gate.inflight_bytes.load(Ordering::Acquire), u64::MAX);
        assert_eq!(gate.counters().declined_busy, 1);
        assert_eq!(gate.counters().admitted, 0);
    }

    #[test]
    fn perf48_memory_only_admission_stays_inline_without_a_runtime() {
        use futures::FutureExt;

        let body = b"resident".to_vec();
        let content = Blake3Digest::from_raw_nar(&body);
        let supplier = Arc::new(MemoryNarSupplier::new([body]));
        let union = Arc::new(UnionNarSupplier::new(vec![supplier.clone()]));
        for gate in [memory_gate(supplier), memory_gate(union)] {
            let gate = Arc::new(gate);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
            assert!(matches!(
                gate.admit_before(content, deadline, None).now_or_never(),
                Some(Some(Serve::Now {
                    response: NarResponse::Nar(_),
                    ..
                }))
            ));
        }
    }

    #[test]
    fn stopped_gate_refuses_admission() {
        let nar = b"held after stop".to_vec();
        let content = Blake3Digest::from_raw_nar(&nar);
        let gate = memory_gate(Arc::new(MemoryNarSupplier::new([nar])));
        gate.stop();
        assert!(matches!(gate.respond(&content), NarResponse::NotHeld));
        assert_eq!(gate.counters().refused_stopped, 1);
        assert_eq!(gate.counters().admitted, 0);
    }

    // -------------------------------------------------------------------------
    // TASK-158: the real-node store-dump / regular-file supplier, cancellation-safe.
    // -------------------------------------------------------------------------

    use proc_supervisor::TaskSupervisor;

    /// A unique-per-run temp path (no external tempdir dep; mirrors the iroh tests).
    fn unique_temp(stem: &str) -> PathBuf {
        let suffix = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        std::env::temp_dir().join(format!("nix-p2p-task158-{stem}-{suffix}"))
    }

    /// A one-content [`CatalogProbe`] that hands back a fixed [`ProbedSupply`], so a test
    /// can drive supply planning and the two-pass serve without the daemon catalog.
    struct OneProbe {
        content: Blake3Digest,
        declared_size: u64,
        make: Box<dyn Fn() -> ProbedSource + Send + Sync>,
    }

    impl CatalogProbe for OneProbe {
        fn probe(&self, content: &Blake3Digest) -> Option<ProbedSupply> {
            (content == &self.content).then(|| ProbedSupply {
                declared_size: self.declared_size,
                source: (self.make)(),
            })
        }
    }

    fn no_codec_process_gate(
        body: &[u8],
        max_serve_duration: Duration,
    ) -> (TaskSupervisor, Arc<ServeGate>, Blake3Digest) {
        let content = Blake3Digest::from_raw_nar(body);
        let probe = OneProbe {
            content,
            declared_size: body.len() as u64,
            make: Box::new(|| ProbedSource::Process {
                program: PathBuf::from("process-must-not-start-for-no-common-codec"),
                args: Vec::new(),
            }),
        };
        let supervisor = TaskSupervisor::new();
        let gate = Arc::new(ServeGate::new(
            ServeBudget {
                max_nar_bytes_uncompressed_nar: 1 << 20,
                max_inflight_bytes_uncompressed_nar: 1 << 30,
                max_serve_duration,
            },
            Arc::new(CatalogNarSupplier::new(probe, "unused-helper")),
            supervisor.handle(),
        ));
        (supervisor, gate, content)
    }
    // -------------------------------------------------------------------------
    // TASK-157: the FETCH-side streaming read core (`read_response_streamed`), unit-bitten
    // over in-memory readers. These are the crisp, load-tolerant bites for AC#1 (mid-stream
    // size abort) and AC#2 (inter-chunk idle bound) - no wall-clock races, no live swarm.
    // -------------------------------------------------------------------------

    use std::pin::Pin;
    use std::sync::atomic::AtomicUsize;
    use std::task::{Context, Poll};

    /// A short body-idle bound for the unit bites: long enough not to flake on a scheduler
    /// hiccup, short enough that the test finishes fast.
    const IDLE: Duration = Duration::from_millis(150);

    /// Frame a complete v4 response using the production Bao codec.
    fn wire_nar(body: &[u8]) -> Vec<u8> {
        wire_nar_codec(body, WireCodec::Raw, DEFAULT_ZSTD_LEVEL)
    }

    /// Frame a ZSTD v4 response with one independently compressed frame per Bao leaf.
    fn wire_nar_zstd(body: &[u8], level: i32) -> Vec<u8> {
        wire_nar_codec(body, WireCodec::Zstd, level)
    }

    fn wire_nar_codec(body: &[u8], codec: WireCodec, level: i32) -> Vec<u8> {
        let mut cursor = io::Cursor::new(body);
        let outboard = nar_v4::create_outboard(&mut cursor, body.len() as u64).unwrap();
        let mut wire = vec![STATUS_NAR, codec.wire()];
        wire.extend_from_slice(&(body.len() as u64).to_le_bytes());
        nar_v4::encode_validated(body, &outboard, &mut wire, codec, level).unwrap();
        wire.extend_from_slice(nar_v4::COMPLETE_MARKER);
        wire
    }

    #[tokio::test]
    async fn ready_wire_fragments_reach_verifier_without_read_ahead() {
        use futures::TryStreamExt;

        for size in [4096, 8192, 16384, NAR_STREAM_CHUNK] {
            let raw = (0..=255u8)
                .cycle()
                .take(2 * NAR_STREAM_CHUNK + 17)
                .collect::<Vec<_>>();
            let content = Blake3Digest::from_raw_nar(&raw);
            let mut reader =
                futures::stream::iter(raw.chunks(size).map(Ok::<_, io::Error>)).into_async_read();
            let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
            let sink = VerifiedNarWireSink {
                sender,
                transport_failure: Arc::new(std::sync::Mutex::new(None)),
            };
            let drain = async {
                let mut bytes = Vec::new();
                let mut count = 0;
                loop {
                    match receiver.recv().await {
                        Some(BaoWireItem::Data(chunk)) => {
                            assert!((1..=NAR_STREAM_CHUNK).contains(&chunk.len()));
                            count += 1;
                            bytes.extend(chunk);
                        }
                        Some(BaoWireItem::End) => break,
                        _ => panic!("missing clean wire end"),
                    }
                }
                assert_eq!(bytes, raw);
                count
            };
            let (result, count) =
                tokio::join!(pump_bao_wire(&mut reader, sink, IDLE, &content), drain);
            result.unwrap();
            let expected = raw.len().div_ceil(size);
            assert_eq!(count, expected, "ready fragment size {size}");
        }
    }

    #[tokio::test]
    async fn stalled_verifier_bounds_wire_read_ahead() {
        use futures::TryStreamExt;

        let content = Blake3Digest::from_raw_nar(b"fixture");
        let reads = AtomicUsize::new(0);
        let mut reader = futures::stream::iter(std::iter::repeat_with(|| {
            reads.fetch_add(1, Ordering::Relaxed);
            Ok::<_, io::Error>([0u8; 4096])
        }))
        .into_async_read();
        let (sender, rx) = tokio::sync::mpsc::channel(1);
        let sink = VerifiedNarWireSink {
            sender,
            transport_failure: Arc::new(std::sync::Mutex::new(None)),
        };
        let pump = pump_bao_wire(&mut reader, sink, IDLE, &content);
        tokio::pin!(pump);
        assert!(futures::poll!(&mut pump).is_pending());
        // One queued fragment plus one blocked on handoff. Extra reads
        // consume bandwidth even when the verifier cannot make progress.
        assert_eq!(
            reads.load(Ordering::Relaxed),
            2,
            "stalled verifier allowed speculative reads"
        );
        let mut rx = rx;
        assert!(matches!(rx.try_recv(), Ok(BaoWireItem::Data(bytes)) if bytes.len() == 4096));
        drop(rx);
        assert!(pump.await.is_err());
        assert_eq!(reads.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn pending_fragment_does_not_hold_ready_bytes_or_block_cancellation() {
        use futures::{StreamExt, TryStreamExt};

        let content = Blake3Digest::from_raw_nar(b"abc");
        let mut reader = futures::stream::iter([Ok::<_, io::Error>(b"abc")])
            .chain(futures::stream::pending())
            .into_async_read();
        let (sender, mut rx) = tokio::sync::mpsc::channel(1);
        let sink = VerifiedNarWireSink {
            sender,
            transport_failure: Arc::new(std::sync::Mutex::new(None)),
        };
        let cancel = async move {
            assert!(matches!(rx.recv().await, Some(BaoWireItem::Data(b)) if b == b"abc"));
            drop(rx);
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                pump_bao_wire(&mut reader, sink, Duration::from_secs(60), &content),
                cancel
            )
        })
        .await
        .expect("ready bytes and cancellation must not wait for another read");
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn wire_error_after_ready_bytes_is_delivered_after_the_bytes() {
        use futures::TryStreamExt;

        let content = Blake3Digest::from_raw_nar(b"abc");
        let mut reader =
            futures::stream::iter([Ok(b"abc"), Err(io::Error::other("reset"))]).into_async_read();
        let (sender, mut rx) = tokio::sync::mpsc::channel(1);
        let sink = VerifiedNarWireSink {
            sender,
            transport_failure: Arc::new(std::sync::Mutex::new(None)),
        };
        let drain = async {
            assert!(matches!(rx.recv().await, Some(BaoWireItem::Data(b)) if b == b"abc"));
            assert!(
                matches!(rx.recv().await, Some(BaoWireItem::Error(e)) if e.to_string() == "reset")
            );
            assert!(rx.recv().await.is_none());
        };
        let (result, ()) = tokio::join!(pump_bao_wire(&mut reader, sink, IDLE, &content), drain);
        assert!(result.is_err());
    }

    /// The async socket pump and blocking verifier have independent lifetimes.
    /// A retained cancellation sender must not prevent normal EOF, and a leaf
    /// that has already been authenticated must be observable before the peer
    /// sends FIN. The final leaf remains withheld until the explicit End item.
    #[tokio::test]
    async fn verified_stream_exposes_early_leaf_and_explicit_end_completes() {
        let raw = (0..((64 * 1024) + 17))
            .map(|index| index as u8)
            .collect::<Vec<_>>();
        let content = Blake3Digest::from_raw_nar(&raw);
        let wire = wire_nar(&raw);
        let (sink, mut verified) =
            verified_nar_stream(content, raw.len() as u64, WireCodec::Raw).await;

        // Exclude the status/codec/raw-size header: this seam carries only the
        // canonical Bao body, COMPLETE marker, and explicit transport End.
        // For this two-leaf tree the body starts with one 64-byte parent
        // pair, then the first 64-KiB leaf. Stop exactly there: receiving the
        // first leaf must not depend on any byte from leaf two.
        let through_first_leaf = 64 + (64 * 1024);
        sink.send(wire[10..10 + through_first_leaf].to_vec())
            .await
            .unwrap();
        let first = tokio::time::timeout(IDLE, verified.next_leaf())
            .await
            .expect("the first authenticated leaf is exposed before any later-leaf byte")
            .expect("the stream has a first leaf");
        assert_eq!(&first[..], &raw[..64 * 1024]);

        sink.send(wire[10 + through_first_leaf..].to_vec())
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(25), verified.next_leaf())
                .await
                .is_err(),
            "the final leaf must remain withheld before clean transport EOF"
        );
        sink.finish().await.unwrap();
        let final_leaf = tokio::time::timeout(IDLE, verified.next_leaf())
            .await
            .expect("clean EOF releases the final authenticated leaf")
            .expect("the stream has a final leaf");
        assert_eq!(&final_leaf[..], &raw[64 * 1024..]);
        assert!(verified.next_leaf().await.is_none());
        assert_eq!(verified.finish().await.unwrap(), raw.len() as u64);
    }

    #[test]
    fn disappearing_wire_sender_is_not_clean_fin_and_never_releases_final_leaf() {
        let raw = vec![0x31; 4096];
        let content = Blake3Digest::from_raw_nar(&raw);
        let wire = wire_nar(&raw);
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        sender
            .try_send(BaoWireItem::Data(wire[10..].to_vec()))
            .unwrap();
        drop(sender);

        let mut reader = BlockingBaoWireReader::new(receiver);
        let mut exposed = Vec::new();
        let error = nar_v4::decode_verified(
            &mut reader,
            bao_tree::blake3::Hash::from(*content.as_bytes()),
            raw.len() as u64,
            WireCodec::Raw,
            |leaf| {
                exposed.push(leaf);
                Ok(())
            },
        )
        .expect_err("sender disappearance without explicit End is not a clean FIN");
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert!(
            error.to_string().contains("without explicit transport End"),
            "unexpected sender-drop error: {error}"
        );
        assert!(
            exposed.is_empty(),
            "the final authenticated leaf must remain withheld without clean FIN"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn blocked_socket_handoff_cannot_queue_a_second_owned_leaf() {
        const LEAF: usize = 64 * 1024;
        for codec in [WireCodec::Raw, WireCodec::Zstd] {
            let raw = vec![0x4d; (3 * LEAF) + 17];
            let mut source = io::Cursor::new(&raw);
            let outboard = nar_v4::create_outboard(&mut source, raw.len() as u64).unwrap();
            let (wire_tx, mut wire_rx) = tokio::sync::mpsc::channel(1);
            let encoder = tokio::task::spawn_blocking(move || {
                let result = nar_v4::encode_validated(
                    &raw[..],
                    &outboard,
                    BlockingChunkWriter::new(wire_tx),
                    codec,
                    DEFAULT_ZSTD_LEVEL,
                );
                result.map(|(_sink, raw_bytes, wire_bytes)| (raw_bytes, wire_bytes))
            });

            let first_leaf = loop {
                let item = tokio::time::timeout(IDLE, wire_rx.recv())
                    .await
                    .expect("encoder hands off its next wire item")
                    .expect("encoder remains connected before its first leaf");
                let is_leaf = match codec {
                    WireCodec::Raw => {
                        // The first leaf of this four-leaf tree carries the
                        // root and left subtree parent pairs in the same item.
                        assert_eq!(item.bytes.len(), 2 * 64 + LEAF);
                        true
                    }
                    WireCodec::Zstd | WireCodec::Lz4 => item.bytes.len() != 64,
                };
                if is_leaf {
                    break item;
                }
                let OwnedWireChunk { mut bytes, recycle } = item;
                bytes.clear();
                recycle.send(bytes).unwrap();
            };

            tokio::time::sleep(Duration::from_millis(25)).await;
            assert!(
                !encoder.is_finished(),
                "{codec:?} encoder must wait for the socket-write acknowledgement"
            );
            assert!(
                matches!(
                    wire_rx.try_recv(),
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty)
                ),
                "{codec:?} handoff must not queue another item behind the owned leaf"
            );

            let OwnedWireChunk { mut bytes, recycle } = first_leaf;
            bytes.clear();
            recycle.send(bytes).unwrap();
            while let Some(item) = wire_rx.recv().await {
                let OwnedWireChunk { mut bytes, recycle } = item;
                bytes.clear();
                let _ = recycle.send(bytes);
            }
            let (raw_bytes, _wire_bytes) = encoder.await.unwrap().unwrap();
            assert_eq!(raw_bytes, ((3 * LEAF) + 17) as u64);
        }
    }

    #[tokio::test]
    async fn verified_stream_waits_for_next_pull_before_allocating_the_next_leaf() {
        const LEAF: usize = 64 * 1024;
        let raw = vec![0x52; (3 * LEAF) + 17];
        let content = Blake3Digest::from_raw_nar(&raw);
        let wire = wire_nar(&raw);
        let (sink, mut verified) =
            verified_nar_stream(content, raw.len() as u64, WireCodec::Raw).await;
        let producer = tokio::spawn(async move {
            for chunk in wire[10..].chunks(16 * 1024) {
                sink.send(chunk.to_vec()).await.unwrap();
            }
            sink.finish().await.unwrap();
        });

        let first = verified.next_leaf().await.expect("first verified leaf");
        assert_eq!(first.len(), LEAF);
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert!(
            matches!(
                verified.leaves.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "the verifier must wait until the caller pulls the next leaf"
        );

        let second = verified.next_leaf().await.expect("second verified leaf");
        assert_eq!(second.len(), LEAF);
        assert_eq!(
            first.len(),
            LEAF,
            "callers may retain an earlier Bytes leaf"
        );
        drop(first);
        drop(second);
        let third = verified.next_leaf().await.expect("third verified leaf");
        assert_eq!(third.len(), LEAF);
        drop(third);
        let final_leaf = verified.next_leaf().await.expect("terminal verified leaf");
        assert_eq!(final_leaf.len(), 17);
        drop(final_leaf);
        assert!(verified.next_leaf().await.is_none());
        assert_eq!(verified.finish().await.unwrap(), raw.len() as u64);
        producer.await.unwrap();
    }

    /// Reciprocal-fetch deadlock regression: every serve worker may be blocked
    /// on peer socket backpressure, yet a fetch verifier must still start and
    /// drain a response. Sharing one permit pool makes the constructor below
    /// wait forever when the serve side is saturated.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_verifier_starts_while_all_serve_worker_permits_are_occupied() {
        let pools = BaoWorkerPools::new(2, 1);
        let _all_serve_permits = Arc::clone(&pools.serve)
            .acquire_many_owned(2)
            .await
            .unwrap();
        assert_eq!(pools.serve.available_permits(), 0);
        assert_eq!(pools.fetch.available_permits(), 1);

        let raw = vec![0x53; 4096];
        let content = Blake3Digest::from_raw_nar(&raw);
        let wire = wire_nar(&raw);
        let (sink, mut verified) = tokio::time::timeout(
            IDLE,
            verified_nar_stream_with_pools(content, raw.len() as u64, WireCodec::Raw, &pools),
        )
        .await
        .expect("fetch verifier pool remains available when serve pool is saturated");

        sink.send(wire[10..].to_vec()).await.unwrap();
        sink.finish().await.unwrap();
        let leaf = tokio::time::timeout(IDLE, verified.next_leaf())
            .await
            .expect("independent fetch verifier authenticates the response")
            .expect("one authenticated leaf");
        assert_eq!(leaf.as_ref(), raw.as_slice());
        assert!(verified.next_leaf().await.is_none());
        assert_eq!(verified.finish().await.unwrap(), raw.len() as u64);
    }

    /// A process-backed admission may reserve bytes while waiting for Bao
    /// capacity, but it must not create a producer process until that capacity
    /// is owned. Cancelling the queued serve releases the reservation without
    /// leaving a process or supervisor entry behind.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn saturated_serve_pool_queues_before_process_start_and_cancels_cleanly() {
        let pools = Arc::new(BaoWorkerPools::new(1, 1));
        let _occupied_serve_permit = Arc::clone(&pools.serve).acquire_owned().await.unwrap();
        let body_path = unique_temp("nar4-permit-before-process-body");
        let started_path = unique_temp("nar4-permit-before-process-started");
        let _files = RemoveTestFiles(vec![body_path.clone(), started_path.clone()]);
        let body = vec![0x54; 4096];
        std::fs::write(&body_path, &body).unwrap();
        let content = Blake3Digest::from_raw_nar(&body);
        let marker_arg = started_path.clone();
        let body_arg = body_path.clone();
        let probe = OneProbe {
            content,
            declared_size: body.len() as u64,
            make: Box::new(move || ProbedSource::Process {
                program: PathBuf::from("sh"),
                args: vec![
                    OsString::from("-c"),
                    OsString::from("printf started > \"$1\"; cat \"$2\""),
                    OsString::from("nar4-permit-before-process"),
                    marker_arg.clone().into_os_string(),
                    body_arg.clone().into_os_string(),
                ],
            }),
        };
        let supervisor = TaskSupervisor::new();
        let gate = Arc::new(ServeGate::new(
            ServeBudget {
                max_nar_bytes_uncompressed_nar: 1 << 20,
                max_inflight_bytes_uncompressed_nar: 1 << 20,
                max_serve_duration: Duration::from_secs(5),
            },
            Arc::new(CatalogNarSupplier::new(probe, "unused-helper")),
            supervisor.handle(),
        ));
        let mock = RequestThenCapture::new(&content, peer_fabric::ACCEPT_RAW);
        let task_gate = Arc::clone(&gate);
        let task_pools = Arc::clone(&pools);
        let serve = tokio::spawn(async move {
            serve_stream_with_process_pools(
                mock,
                task_gate,
                test_peer(),
                task_pools.as_ref(),
                None,
            )
            .await;
        });

        tokio::time::timeout(Duration::from_secs(1), async {
            while gate.inflight_bytes.load(Ordering::Acquire) != body.len() as u64 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("process serve reaches admission while Bao capacity is occupied");
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert!(
            !serve.is_finished(),
            "serve remains queued for Bao capacity"
        );
        assert_eq!(
            supervisor.process_jobs().active_len(),
            0,
            "queued Bao work must not create a supervised producer"
        );
        assert!(
            !started_path.exists(),
            "producer command must not execute before a serve permit is owned"
        );

        serve.abort();
        let _ = serve.await;
        tokio::time::timeout(Duration::from_secs(1), async {
            while gate.inflight_bytes.load(Ordering::Acquire) != 0
                || supervisor.process_jobs().active_len() != 0
            {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("cancelling queued serve releases reservation and process state");
    }

    #[tokio::test]
    async fn prematurely_finished_verified_stream_cancels_without_deadlock() {
        let content = Blake3Digest::from_bytes([0x5a; 32]);
        let (_sink, verified) = verified_nar_stream(content, 1, WireCodec::Raw).await;
        let error = tokio::time::timeout(IDLE, verified.finish())
            .await
            .expect("premature finish must cancel and reap the verifier")
            .expect_err("premature finish must not claim success");
        assert!(
            matches!(error, TransferError::Unavailable(ref why) if why.contains("before all authenticated leaves")),
            "unexpected premature-finish error: {error}"
        );
    }

    #[tokio::test]
    async fn authenticated_first_leaf_timing_uses_request_origin() {
        let raw = vec![0x42; (64 * 1024) + 1];
        let content = Blake3Digest::from_raw_nar(&raw);
        let mut reader = futures::io::Cursor::new(wire_nar(&raw));
        let request_started = std::time::Instant::now()
            .checked_sub(Duration::from_millis(20))
            .unwrap();
        let response = read_response_streamed_since(
            &mut reader,
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            IDLE,
            &content,
            request_started,
            peer_fabric::ACCEPT_RAW_AND_ZSTD,
        )
        .await
        .unwrap();
        assert_eq!(response.bytes, raw);
        assert!(
            response.authenticated_first_leaf_ns >= 20_000_000,
            "timing must include request/header time, not restart at verifier creation"
        );
    }

    /// A reader that yields the status byte, the RAW codec byte, THEN one real body chunk,
    /// THEN STALLS FOREVER (never another byte, never EOF). The successful body chunk is the
    /// point: it proves the body-idle guard is re-armed PER read (the stall it must catch
    /// happens AFTER a chunk was already delivered), not merely on the first body read.
    /// Phases: 0=status, 1=codec byte, 2=one body chunk, 3=stall.
    struct StatusChunkThenStall {
        prefix: io::Cursor<Vec<u8>>,
        sent_partial_proof: bool,
    }

    impl AsyncRead for StatusChunkThenStall {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            if self.prefix.position() as usize != self.prefix.get_ref().len() {
                return Poll::Ready(std::io::Read::read(&mut self.prefix, buf));
            }
            if !self.sent_partial_proof {
                self.sent_partial_proof = true;
                let n = buf.len().min(32);
                buf[..n].fill(0x5a);
                Poll::Ready(Ok(n))
            } else {
                Poll::Pending
            }
        }
    }

    /// AC#1 declared-size bite: v4 carries exact raw geometry in its fixed header. A value above
    /// signed `expected_size` is rejected before reading or allocating the Bao body, rather than
    /// after buffering the whole (here 512 KiB) NAR. `TooLarge::streamed` retains its historical
    /// field name but reports the rejected declared raw size on v4.
    #[tokio::test]
    async fn read_rejects_declared_raw_size_above_signed_limit_before_body() {
        let big = vec![0x5au8; 512 * 1024];
        let content = Blake3Digest::from_raw_nar(&big); // honest hash; only SIZE is over
        let cap: u64 = 4 * 1024; // the consumer signed 4 KiB
        let wire = wire_nar(&big);
        let mut reader = futures::io::Cursor::new(wire);

        let err = read_response_streamed(
            &mut reader,
            Some(SignedNarSize::from_verified_narinfo(cap)),
            IDLE,
            &content,
        )
        .await
        .expect_err("an over-signed-size stream must abort");
        match err {
            TransferError::TooLarge { limit, streamed } => {
                assert_eq!(limit, cap, "the abort limit is the signed expected_size");
                assert!(
                    streamed > cap,
                    "declared raw size ({streamed}) must exceed the signed cap ({cap})"
                );
                assert_eq!(
                    streamed,
                    big.len() as u64,
                    "v4 rejects the exact raw_size header before reading its body"
                );
            }
            other => panic!("expected TooLarge, got {other}"),
        }
    }

    /// A hostile provider that DECLARES a raw geometry far above the signed cap and stands
    /// ready to stream an attacker-chosen huge body. This reader hands over ONLY the 10-byte
    /// v4 prelude (status + codec + declared `raw_size`); every byte past it is an EXPLODING
    /// tail that RECORDS the read (`body_reads`). It is the physical embodiment of the risk-6
    /// wasted-download DoS: if the fetch pulls the body, that pull is observable.
    ///
    /// Phases: header bytes drain from `prelude`; any read past it is a body read.
    struct HeaderThenExplodingBody {
        prelude: io::Cursor<Vec<u8>>,
        body_reads: Arc<AtomicUsize>,
    }

    impl AsyncRead for HeaderThenExplodingBody {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            let served = self.prelude.position();
            let total = self.prelude.get_ref().len() as u64;
            if served < total {
                // Still inside the 10-byte prelude: serve header bytes verbatim.
                return Poll::Ready(io::Read::read(&mut self.prelude, buf));
            }
            // The body was requested. In a real fetch this is where the attacker's
            // over-declared blob would start streaming. Record it and end the stream so
            // the failure surfaces as a missed abort, not a hang.
            self.body_reads.fetch_add(1, Ordering::SeqCst);
            Poll::Ready(Ok(0))
        }
    }

    /// Drive a `read_response_streamed` against a provider that declares `declared` raw bytes
    /// and then EXPLODES on the body, returning the abort error and how many times the body was
    /// pulled. `body_pulls == 0` is the risk-6 DoS property: the over-declared blob never began
    /// downloading. No `declared`-sized buffer is ever allocated - the body is refused first.
    async fn abort_pulls_for(declared: u64, signed: Option<u64>) -> (TransferError, usize) {
        let content = Blake3Digest::from_bytes([0x33; 32]);
        // The 10-byte v4 prelude ONLY: status, RAW codec, 8-byte LE declared size.
        let mut prelude = vec![STATUS_NAR, WireCodec::Raw.wire()];
        prelude.extend_from_slice(&declared.to_le_bytes());
        let body_reads = Arc::new(AtomicUsize::new(0));
        let mut reader = HeaderThenExplodingBody {
            prelude: io::Cursor::new(prelude),
            body_reads: body_reads.clone(),
        };
        let err = read_response_streamed(
            &mut reader,
            signed.map(SignedNarSize::from_verified_narinfo),
            IDLE,
            &content,
        )
        .await
        .expect_err("an over-declared body must abort, never stream");
        (err, body_reads.load(Ordering::SeqCst))
    }

    /// AC#2 (TASK-46) the DECISIVE DoS bite: the over-declared abort fires BEFORE a single
    /// body byte is downloaded, so a lying claim pointing at an attacker-chosen huge blob costs
    /// a 10-byte header read, not a full transfer. Strictly stronger than
    /// `read_rejects_declared_raw_size_above_signed_limit_before_body` (a `Cursor` over a
    /// fully-buffered body cannot witness "the body was never read"): here the body is an
    /// exploding tail whose first pull is counted, so the oracle observes the exact
    /// wasted-download boundary the defense must hold.
    ///
    /// Two cases, because two guards jointly protect the SIGNED path but only ONE protects the
    /// cold-start path - so the cases ATTRIBUTE the body-not-read property to the right guard:
    ///   * COLD START (`signed == None`): the running cap is the 256 MiB floor and the
    ///     `raw_size != expected` sibling check is SKIPPED, so `raw_size > cap` is the ONLY
    ///     guard on the body. Disabling it lets the exploding body stream (`body_pulls > 0`) -
    ///     the clean, attributable mutation bite for THIS guard.
    ///   * SIGNED NarSize (the headline): a declared 8 GiB over a signed 4 KiB. `body_pulls`
    ///     is still 0; here `raw_size > cap` and `raw_size != expected` REDUNDANTLY protect the
    ///     body, which is the belt-and-braces the shipped path actually has.
    ///
    /// All sizes are UNCOMPRESSED signed-NarSize units, never a compressed FileSize (the
    /// recurring unit trap).
    ///
    /// BITE (mutation-proven): delete the `if raw_size > cap { TooLarge }` guard in
    /// `read_response_streamed_since`; the COLD-START case then proceeds into
    /// `verified_nar_stream` + `pump_bao_wire`, which pull the exploding body - `body_pulls`
    /// becomes non-zero and this fails at the body-read boundary.
    #[tokio::test]
    async fn over_declared_body_aborts_before_any_body_byte_is_downloaded() {
        const FLOOR_OVER: u64 = 8 * 1024 * 1024 * 1024; // 8 GiB, over the 256 MiB cold floor
        const SIGNED: u64 = 4 * 1024; // a 4 KiB signed NarSize
        const SIGNED_OVER: u64 = 8 * 1024 * 1024 * 1024; // 8 GiB claimed against 4 KiB signed

        // COLD START: only `raw_size > cap` (vs the floor) stands between us and the body.
        let (err, body_pulls) = abort_pulls_for(FLOOR_OVER, None).await;
        // THE DoS ORACLE FIRST, so the failure ATTRIBUTES to the wasted-download boundary (not
        // to an incidental error-type mismatch): with the guard deleted, the code enters the
        // verifier and pulls the exploding body, so `body_pulls > 0` and THIS line bites.
        assert_eq!(
            body_pulls, 0,
            "cold-start: the abort must fire before the body is read; a non-zero pull is a \
             downloaded blob (this is the guard-attributable DoS bite)"
        );
        match err {
            TransferError::TooLarge { limit, streamed } => {
                assert_eq!(limit, MAX_NAR_RESPONSE_BYTES, "cold-start cap is the floor");
                assert_eq!(
                    streamed, FLOOR_OVER,
                    "reported over-size is the declared raw_size"
                );
            }
            other => panic!("cold-start over-floor must be TooLarge before body, got {other}"),
        }

        // SIGNED NarSize headline: an 8 GiB claim against a 4 KiB signed size, refused early.
        let (err, body_pulls) = abort_pulls_for(SIGNED_OVER, Some(SIGNED)).await;
        assert_eq!(
            body_pulls, 0,
            "signed: no body byte pulled for an over-signed claim"
        );
        match err {
            TransferError::TooLarge { limit, streamed } => {
                assert_eq!(limit, SIGNED, "the abort limit is the signed NarSize");
                assert_eq!(
                    streamed, SIGNED_OVER,
                    "reported over-size is the declared raw_size"
                );
            }
            other => panic!("signed over-size must be TooLarge before body, got {other}"),
        }

        // CONTRAST: a within-bound claim (declared == signed) proceeds normally and streams its
        // whole body - the abort does not falsely fire on an honest transfer.
        let honest = b"an honest NAR whose declared size equals the signed NarSize".to_vec();
        let honest_content = Blake3Digest::from_raw_nar(&honest);
        let mut honest_reader = futures::io::Cursor::new(wire_nar(&honest));
        let got = read_response_streamed(
            &mut honest_reader,
            Some(SignedNarSize::from_verified_narinfo(honest.len() as u64)),
            IDLE,
            &honest_content,
        )
        .await
        .expect("a within-bound transfer streams normally");
        assert_eq!(
            got, honest,
            "the honest within-bound NAR round-trips in full"
        );
    }

    /// AC#1 the cold-start floor: with NO signed size the running cap is the 256 MiB floor,
    /// so a modest honest body still round-trips (the floor does not falsely abort it).
    #[tokio::test]
    async fn read_without_expected_size_uses_the_floor_and_accepts_a_modest_body() {
        let body = b"a cold-start fetch with no signed size still streams fine".to_vec();
        let content = Blake3Digest::from_raw_nar(&body);
        let mut reader = futures::io::Cursor::new(wire_nar(&body));
        let got = read_response_streamed(&mut reader, None, IDLE, &content)
            .await
            .expect("a modest body under the floor round-trips with no signed size");
        assert_eq!(got, body);
    }

    /// AC#2 the DECISIVE inter-chunk idle bite: a provider sends the status byte AND one real
    /// body chunk, THEN stalls forever. The read must fail on the BODY-IDLE bound (within it),
    /// not hang - proving the idle guard is re-armed PER chunk and fires on a stall that
    /// happens AFTER a chunk already streamed, distinct from `total_timeout`. BITE: guard only
    /// the FIRST body read (or drop the per-read `timeout(body_idle_timeout, ..)`) and this
    /// hangs forever on the post-chunk stall.
    #[tokio::test]
    async fn read_aborts_on_inter_chunk_stall_within_the_idle_bound() {
        let content = Blake3Digest::from_bytes([0x11; 32]);
        let raw_size = 1u64 << 20;
        let mut prefix = vec![STATUS_NAR, WireCodec::Raw.wire()];
        prefix.extend_from_slice(&raw_size.to_le_bytes());
        let mut reader = StatusChunkThenStall {
            prefix: io::Cursor::new(prefix),
            sent_partial_proof: false,
        };
        let started = std::time::Instant::now();
        // A cap far above the 1 KiB chunk, so ONLY the post-chunk idle stall can abort here.
        let err = read_response_streamed(
            &mut reader,
            Some(SignedNarSize::from_verified_narinfo(1 << 20)),
            IDLE,
            &content,
        )
        .await
        .expect_err("a post-chunk stall must abort on the re-armed idle bound");
        let elapsed = started.elapsed();
        match err {
            TransferError::Unavailable(why) => assert!(
                why.contains("stalled"),
                "expected a body-idle stall abort, got: {why}"
            ),
            other => panic!("expected Unavailable(stalled), got {other}"),
        }
        // It fired on the idle bound, not after some far larger wall-clock wait.
        assert!(
            elapsed < IDLE * 20,
            "the idle abort took {elapsed:?}, far past the {IDLE:?} bound - it did not fire on idle"
        );
    }

    /// A provider whose bytes do NOT match the requested root (same length, different bytes)
    /// fails at the first inconsistent Bao leaf and never exposes untrusted bytes.
    #[tokio::test]
    async fn read_rejects_bytes_that_do_not_hash_to_the_requested_identity() {
        let wanted = b"the honest bytes the consumer asked for".to_vec();
        let requested = Blake3Digest::from_raw_nar(&wanted);
        let corrupt = b"different bytes of the same length !!!!".to_vec();
        assert_eq!(wanted.len(), corrupt.len());
        let mut reader = futures::io::Cursor::new(wire_nar(&corrupt));
        let err = read_response_streamed(
            &mut reader,
            Some(SignedNarSize::from_verified_narinfo(wanted.len() as u64)),
            IDLE,
            &requested,
        )
        .await
        .expect_err("corrupt bytes must fail Bao authentication");
        match err {
            TransferError::AuthenticationFailed { expected, reason } => {
                assert_eq!(expected, requested);
                assert!(
                    reason.to_ascii_lowercase().contains("leaf hash mismatch"),
                    "{reason}"
                );
            }
            other => panic!("expected AuthenticationFailed, got {other}"),
        }
    }

    // -------------------------------------------------------------------------
    // TASK-99: the negotiated-codec wire, bitten over in-memory readers. The zstd body is
    // decoded by the SAME `read_response_streamed` path, so these prove the compressed link
    // round-trips, keeps the frozen blob id, and fails closed on bomb/corruption/truncation.
    // -------------------------------------------------------------------------

    /// AC#1/#3 the compressed round-trip: a server that ships a zstd body and a fetcher that
    /// decodes it yield the EXACT raw nar, hashing to the SAME BLAKE3(RawNarV1) id as the
    /// uncompressed path. Proven by writing a real serve response (`write_response` with the
    /// negotiated codec) and reading it back through the fetch path.
    #[tokio::test]
    async fn zstd_body_round_trips_and_keeps_the_frozen_blob_id() {
        let raw = b"a real-ish nar body that compresses well because it repeats".repeat(500);
        let content = Blake3Digest::from_raw_nar(&raw);

        // Serve side: frame a Nar response with the negotiated zstd codec.
        let mut wire = futures::io::Cursor::new(Vec::new());
        write_response(
            &mut wire,
            NarResponse::Nar(Arc::new(raw.clone())),
            WireCodec::Zstd,
            DEFAULT_ZSTD_LEVEL,
            &content,
        )
        .await
        .expect("serve writes the compressed response");
        let wire = wire.into_inner();
        assert!(
            (wire.len() as u64) < raw.len() as u64,
            "the compressed wire ({}) must be smaller than the raw nar ({})",
            wire.len(),
            raw.len()
        );

        // Fetch side: decode it, bounded by the signed uncompressed size.
        let mut reader = futures::io::Cursor::new(wire);
        let got = read_response_streamed(
            &mut reader,
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            IDLE,
            &content,
        )
        .await
        .expect("fetch decodes the compressed body");
        assert_eq!(got, raw, "the decoded nar is byte-identical to the raw nar");
        assert_eq!(
            Blake3Digest::from_raw_nar(&got),
            content,
            "the frozen blob id is unchanged by compression (AC#1)"
        );
    }

    /// AC#1 the multi-holder property: two servers compressing the SAME nar at DIFFERENT
    /// levels produce DIFFERENT wire bytes, but a fetcher decodes either to the same nar and
    /// the same blob id - so both can serve one fetch keyed by that id.
    #[tokio::test]
    async fn two_levels_serve_one_blob_id() {
        let raw = b"different compressor settings must not fork the content id".repeat(300);
        let content = Blake3Digest::from_raw_nar(&raw);

        let mut got = Vec::new();
        let mut wires = Vec::new();
        for level in [1, 19] {
            let mut wire = futures::io::Cursor::new(Vec::new());
            write_response(
                &mut wire,
                NarResponse::Nar(Arc::new(raw.clone())),
                WireCodec::Zstd,
                level,
                &content,
            )
            .await
            .unwrap();
            let wire = wire.into_inner();
            let mut reader = futures::io::Cursor::new(wire.clone());
            let decoded = read_response_streamed(
                &mut reader,
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
                IDLE,
                &content,
            )
            .await
            .expect("either level decodes to the same nar");
            assert_eq!(Blake3Digest::from_raw_nar(&decoded), content);
            got.push(decoded);
            wires.push(wire);
        }
        assert_ne!(
            wires[0], wires[1],
            "different levels give different wire bytes"
        );
        assert_eq!(got[0], got[1], "but the same decoded nar");
    }

    /// AC#6 size-bound bite: even a highly compressible response whose v4 header declares FAR
    /// more raw data than the signed size is rejected before decoding any leaf.
    #[tokio::test]
    async fn zstd_response_above_signed_raw_size_rejects_before_decode() {
        let bomb = vec![0u8; 8 * 1024 * 1024]; // 8 MiB of zeros -> tiny zstd frame
        let content = Blake3Digest::from_raw_nar(&bomb);
        let wire = wire_nar_zstd(&bomb, DEFAULT_ZSTD_LEVEL);
        assert!(wire.len() < 64 * 1024, "the bomb is tiny on the wire");
        let cap: u64 = 64 * 1024; // the fetcher signed only 64 KiB
        let mut reader = futures::io::Cursor::new(wire);
        let err = read_response_streamed(
            &mut reader,
            Some(SignedNarSize::from_verified_narinfo(cap)),
            IDLE,
            &content,
        )
        .await
        .expect_err("a decompression bomb must abort");
        match err {
            TransferError::TooLarge { limit, streamed } => {
                assert_eq!(limit, cap);
                assert_eq!(
                    streamed,
                    bomb.len() as u64,
                    "v4 rejects the declared raw_size before decoding any leaf"
                );
            }
            other => panic!("expected TooLarge, got {other}"),
        }
    }

    /// AC#3 corruption ON THE WIRE: a flipped byte inside a leaf's zstd frame fails the fetch
    /// (either a frame error or a Bao mismatch), never a silent short/wrong nar.
    #[tokio::test]
    async fn corrupt_zstd_frame_fails_the_fetch() {
        let raw = b"honest compressed nar bytes to be corrupted mid-frame".repeat(100);
        let content = Blake3Digest::from_raw_nar(&raw);
        let mut wire = wire_nar_zstd(&raw, DEFAULT_ZSTD_LEVEL);
        // Flip a byte inside the frame (past the status+codec+magic bytes).
        let mid = wire.len() / 2;
        wire[mid] ^= 0xff;
        let mut reader = futures::io::Cursor::new(wire);
        let result = read_response_streamed(
            &mut reader,
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            IDLE,
            &content,
        )
        .await;
        assert!(
            result.is_err(),
            "a corrupt zstd frame must fail the fetch, got {result:?}"
        );
    }

    /// AC#3 truncation ON THE WIRE: cutting the v4 response before its final leaf/COMPLETE is
    /// rejected by leaf framing or Bao authentication; a correct-but-short NAR is never released.
    #[tokio::test]
    async fn truncated_zstd_frame_fails_at_the_codec() {
        let raw = b"a nar whose compressed frame is cut short before EOF".repeat(120);
        let content = Blake3Digest::from_raw_nar(&raw);
        let full = wire_nar_zstd(&raw, DEFAULT_ZSTD_LEVEL);
        let truncated = full[..full.len() - 6].to_vec(); // drop the frame tail
        let mut reader = futures::io::Cursor::new(truncated);
        let err = read_response_streamed(
            &mut reader,
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            IDLE,
            &content,
        )
        .await
        .expect_err("a truncated frame must fail rather than yield a short nar");
        match err {
            TransferError::AuthenticationFailed { reason, .. } => assert!(
                reason.contains("failed to fill")
                    || reason.contains("truncated")
                    || reason.contains("early eof")
                    || reason.contains("LeafNotFound"),
                "a truncated v4 body must fail authentication/framing, got {reason}"
            ),
            other => panic!("expected v4 authentication/framing failure, got {other}"),
        }
    }

    /// AC#5 an unknown codec byte from an untrusted server fails the fetch (never guesses a
    /// framing).
    #[tokio::test]
    async fn unknown_codec_byte_fails_the_fetch() {
        let content = Blake3Digest::from_bytes([0x33; 32]);
        let mut wire = vec![STATUS_NAR, 0x7f]; // 0x7f is not a known codec
        wire.extend_from_slice(&1024u64.to_le_bytes());
        let mut reader = futures::io::Cursor::new(wire);
        let err = read_response_streamed(
            &mut reader,
            Some(SignedNarSize::from_verified_narinfo(1024)),
            IDLE,
            &content,
        )
        .await
        .expect_err("an unknown codec must fail");
        match err {
            TransferError::Unavailable(why) => {
                assert!(why.contains("unknown NAR codec"), "got: {why}")
            }
            other => panic!("expected Unavailable(unknown codec), got {other}"),
        }
    }

    /// A serve-side mock: yields a fixed 33-byte request (digest + accept) on read, then
    /// PENDS (a Memory serve never reads again after admit), and CAPTURES everything the
    /// server writes into a shared buffer for inspection. Lets a test drive `serve_stream`
    /// end to end (the accept -> negotiate -> codec path) without a full duplex.
    struct RequestThenCapture {
        request: [u8; 33],
        read_pos: usize,
        written: Arc<std::sync::Mutex<Vec<u8>>>,
        close_pending_once: bool,
        close_started: bool,
        fail_after_response_bytes: Option<usize>,
    }

    pub(crate) fn captured_request(
        body: &[u8],
        partial: bool,
    ) -> (
        impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        Arc<std::sync::Mutex<Vec<u8>>>,
    ) {
        let content = Blake3Digest::from_raw_nar(body);
        let mut stream = RequestThenCapture::new(&content, peer_fabric::ACCEPT_RAW);
        if partial {
            // Return a single byte, then stay pending forever.
            stream.read_pos = 32;
        }
        let captured = stream.written.clone();
        (stream, captured)
    }

    impl RequestThenCapture {
        fn new(content: &Blake3Digest, accept: u8) -> Self {
            let mut request = [0u8; 33];
            request[..32].copy_from_slice(content.as_bytes());
            request[32] = accept;
            RequestThenCapture {
                request,
                read_pos: 0,
                written: Arc::new(std::sync::Mutex::new(Vec::new())),
                close_pending_once: false,
                close_started: false,
                fail_after_response_bytes: None,
            }
        }

        /// Model a requester that closes its request half as soon as response
        /// FIN is observable. The provider's first `poll_close` deliberately
        /// returns Pending so, on the next poll, both exchange completion and
        /// `consumer_hung_up` are ready and select ordering is exercised.
        fn with_close_completion_race(mut self) -> Self {
            self.close_pending_once = true;
            self
        }

        fn with_write_failure(mut self) -> Self {
            self.fail_after_response_bytes = Some(0);
            self
        }

        fn with_write_failure_after(mut self, response_bytes: usize) -> Self {
            self.fail_after_response_bytes = Some(response_bytes);
            self
        }
    }

    impl AsyncRead for RequestThenCapture {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            if self.read_pos < self.request.len() && !buf.is_empty() {
                let start = self.read_pos;
                let n = (self.request.len() - start).min(buf.len());
                buf[..n].copy_from_slice(&self.request[start..start + n]);
                self.read_pos += n;
                Poll::Ready(Ok(n))
            } else if self.close_pending_once && self.close_started {
                Poll::Ready(Ok(0))
            } else {
                Poll::Pending // connected but idle (a Memory serve does not read again)
            }
        }
    }

    impl AsyncWrite for RequestThenCapture {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            if let Some(limit) = self.fail_after_response_bytes {
                let already_written = self.written.lock().unwrap().len();
                if already_written >= limit {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "synthetic response write failure",
                    )));
                }
                let accepted = (limit - already_written).min(buf.len());
                self.written
                    .lock()
                    .unwrap()
                    .extend_from_slice(&buf[..accepted]);
                return Poll::Ready(Ok(accepted));
            }
            self.written.lock().unwrap().extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            if self.close_pending_once && !self.close_started {
                self.close_started = true;
                cx.waker().wake_by_ref();
                Poll::Pending
            } else {
                Poll::Ready(Ok(()))
            }
        }
    }

    /// A process-backed request with an empty accept mask is declined before either regeneration
    /// pass. A completed decline and a socket failure are distinct outcomes, but neither is a
    /// completed NAR serve or a supplier failure, so both release the reservation without changing
    /// the existing admission counters.
    #[tokio::test]
    async fn process_no_common_codec_classifies_completed_and_failed_decline_writes() {
        let body = b"process source that codec negotiation must reject before start";
        let (supervisor, gate, content) = no_codec_process_gate(body, Duration::from_secs(1));

        let success = RequestThenCapture::new(&content, 0);
        let success_wire = Arc::clone(&success.written);
        serve_stream(success, Arc::clone(&gate), test_peer()).await;
        assert_eq!(
            success_wire.lock().unwrap().as_slice(),
            [STATUS_DECLINED, DeclineReason::NoCommonCodec.wire()],
            "successful branch writes the exact no-common-codec decline"
        );
        assert_eq!(gate.counters(), ServeCounters::default());
        assert_eq!(gate.inflight_bytes.load(Ordering::Acquire), 0);
        assert_eq!(supervisor.process_jobs().active_len(), 0);

        let failed = RequestThenCapture::new(&content, 0).with_write_failure();
        serve_stream(failed, Arc::clone(&gate), test_peer()).await;
        assert_eq!(
            gate.counters(),
            ServeCounters::default(),
            "transport failure is neither a completed serve nor a supply failure"
        );
        assert_eq!(gate.inflight_bytes.load(Ordering::Acquire), 0);
        assert_eq!(supervisor.process_jobs().active_len(), 0);
    }

    /// TASK-297 charge-at-spawn: a process-backed request with an empty accept mask is DECLINED at
    /// codec negotiation - BEFORE the spawn - so the amplification budget is NEVER consulted. A control
    /// request that DOES negotiate a codec reaches the SPAWN and is charged exactly once (both passes),
    /// even though the (nonexistent) program then fails to start - the charge is at spawn, not at output.
    ///
    /// MUTATION: move the charge into `ServeGate::admit` (before codec negotiation) and the accept=0
    /// request charges -> `charges() == 0` reddens. This is what closes the cheap-33-byte-probe
    /// global-exhaustion vector.
    #[tokio::test]
    async fn a_declined_before_spawn_request_charges_nothing() {
        let body = b"process source whose regenerate must never be charged for a no-codec probe";
        let content = Blake3Digest::from_raw_nar(body);
        let probe = OneProbe {
            content,
            declared_size: body.len() as u64,
            make: Box::new(|| ProbedSource::Process {
                program: PathBuf::from("process-must-not-start-for-no-common-codec"),
                args: Vec::new(),
            }),
        };
        let supervisor = TaskSupervisor::new();
        let admission = Arc::new(CountingAdmission::new(true));
        let gate = Arc::new(
            ServeGate::new(
                ServeBudget {
                    max_nar_bytes_uncompressed_nar: 1 << 20,
                    max_inflight_bytes_uncompressed_nar: 1 << 30,
                    max_serve_duration: Duration::from_secs(1),
                },
                Arc::new(CatalogNarSupplier::new(probe, "unused-helper")),
                supervisor.handle(),
            )
            .with_derive_admission(admission.clone() as Arc<dyn ServeDeriveAdmission>),
        );

        // accept=0 -> NoCommonCodec BEFORE the spawn -> the amplification budget is NOT consulted.
        let no_codec = RequestThenCapture::new(&content, 0);
        let no_codec_wire = Arc::clone(&no_codec.written);
        serve_stream(no_codec, Arc::clone(&gate), test_peer()).await;
        assert_eq!(
            no_codec_wire.lock().unwrap().as_slice(),
            [STATUS_DECLINED, DeclineReason::NoCommonCodec.wire()],
            "an empty accept mask is declined at negotiation"
        );
        assert_eq!(
            admission.charges(),
            0,
            "a request declined BEFORE the spawn (accept=0) must charge nothing; a non-zero count              means the cheap-probe global-exhaustion vector is open"
        );

        // Control: a negotiable request REACHES the spawn and is charged exactly once for both passes -
        // even though the nonexistent program then fails to start. The charge is at spawn, NEVER refunded.
        let raw = RequestThenCapture::new(&content, peer_fabric::ACCEPT_RAW);
        serve_stream(raw, Arc::clone(&gate), test_peer()).await;
        assert_eq!(
            admission.charges(),
            1,
            "a negotiable request charges the amplification budget exactly once, at the spawn"
        );
        assert_eq!(
            admission.last_dumps(),
            SERVE_DUMP_PASSES,
            "the serve charges both regeneration passes (2), not one"
        );
    }

    /// TASK-297 charge-at-spawn (the exploit closer): a process serve that is CANCELLED mid-dump - here
    /// the child emits one byte then BLOCKS, so pass-1 never completes and the serve ends at its
    /// absolute deadline - STAYS CHARGED. The charge is taken at the spawn, so cancellation timing (and
    /// the 32 KiB in-child-buffer window) is irrelevant: the peer caused the spawn, so it is charged.
    ///
    /// MUTATION: add back ANY refund-on-cancel (or move the charge to after the full pass-1, which
    /// never completes here) and `charges() == 1` still holds but the REAL-ledger sibling oracle in
    /// serve_derive_wiring.rs (global_bytes_used stays 2*declared) reddens; here we pin that the spawn
    /// was charged exactly once despite the mid-dump cancellation.
    #[tokio::test]
    async fn a_process_serve_cancelled_mid_dump_stays_charged_at_spawn() {
        let content = Blake3Digest::from_raw_nar(
            b"a content whose source emits one byte then blocks forever",
        );
        let probe = OneProbe {
            content,
            declared_size: 64, // declared larger than the one byte emitted, so pass-1 blocks
            make: Box::new(|| ProbedSource::Process {
                program: PathBuf::from("sh"),
                args: vec![OsString::from("-c"), OsString::from("printf x; sleep 30")],
            }),
        };
        let supervisor = TaskSupervisor::new();
        let admission = Arc::new(CountingAdmission::new(true));
        let gate = Arc::new(
            ServeGate::new(
                ServeBudget {
                    max_nar_bytes_uncompressed_nar: 1 << 20,
                    max_inflight_bytes_uncompressed_nar: 1 << 30,
                    // Short absolute deadline so the serve is cancelled promptly while pass-1 blocks.
                    max_serve_duration: Duration::from_millis(500),
                },
                Arc::new(CatalogNarSupplier::new(probe, "unused-helper")),
                supervisor.handle(),
            )
            .with_derive_admission(admission.clone() as Arc<dyn ServeDeriveAdmission>),
        );

        let raw = RequestThenCapture::new(&content, peer_fabric::ACCEPT_RAW);
        serve_stream(raw, Arc::clone(&gate), test_peer()).await;
        assert_eq!(
            admission.charges(),
            1,
            "a spawned regenerate cancelled mid-dump is charged exactly once, at the spawn (never              refunded)"
        );
        assert_eq!(admission.last_dumps(), SERVE_DUMP_PASSES);
    }

    // -------------------------------------------------------------------------
    // The IN-PROCESS store-path source: production is deferred to the admitted serve, and a
    // declined serve performs ZERO filesystem production.
    // -------------------------------------------------------------------------

    /// Serialises the tests that observe [`STORE_PATH_DUMP_CALLS`]: it is a process-wide
    /// counter, so equality assertions must not race a sibling test's concurrent serve.
    static DUMP_COUNTER_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Read this process's `rchar` (bytes returned by read() syscalls, from `/proc/self/io`):
    /// the process-wide signal of "did anything read FILE CONTENTS", catching eager
    /// production even at a call site the dump counter does not instrument.
    fn read_rchar() -> Option<u64> {
        let io = std::fs::read_to_string("/proc/self/io").ok()?;
        io.lines()
            .find_map(|line| line.strip_prefix("rchar:"))?
            .trim()
            .parse()
            .ok()
    }

    /// A unique temp STORE TREE (one payload file) with its true in-process NAR, so a
    /// store-path serve test gets a real filesystem walk and the exact declared size. The
    /// payload is far larger than any incidental read, so production is unmistakable.
    fn small_store_tree() -> (PathBuf, Vec<u8>) {
        let root = unique_temp("store-path-serve");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("payload"), vec![7u8; 512 * 1024]).unwrap();
        let nar = peer_fabric::nar_dump::dump(&root, peer_fabric::nar_dump::IN_PROCESS_MAX_BYTES)
            .unwrap();
        (root, nar)
    }

    /// A store-path supplier over a real temp tree: the probe is INERT (the path only),
    /// matching the daemon bridge's small-path plan.
    fn store_path_supplier(root: &std::path::Path, nar: &[u8]) -> CatalogNarSupplier {
        let root = root.to_path_buf();
        let probe = OneProbe {
            content: Blake3Digest::from_raw_nar(nar),
            declared_size: nar.len() as u64,
            make: Box::new(move || ProbedSource::StorePath(root.to_path_buf())),
        };
        CatalogNarSupplier::new(probe, "unused-helper")
    }

    #[test]
    fn security_sec76_dropped_request_skips_queued_store_work() {
        use futures::FutureExt;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (release, wait) = std::sync::mpsc::channel();
            let (started, ready) = tokio::sync::oneshot::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                let _ = wait.recv();
            });
            ready.await.unwrap();
            let calls = Arc::new(AtomicU64::new(0));
            let worker_calls = calls.clone();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            // Poll once to enqueue behind the blocker, then drop the request.
            let queued = store_work_before(deadline, None, move || {
                worker_calls.fetch_add(1, Ordering::Relaxed);
            });
            assert!(queued.now_or_never().is_none());
            release.send(()).unwrap();
            blocker.await.unwrap();
            // A sentinel on the sole blocking thread fences the cancelled job.
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            assert_eq!(calls.load(Ordering::Relaxed), 0);
        });
    }

    #[tokio::test]
    async fn security_sec76_timed_out_store_dump_retains_count_and_bytes_until_exit() {
        let _guard = DUMP_COUNTER_LOCK.lock().await;
        let root = unique_temp("paused-store-dump");
        let nar = b"fixture";
        let size = nar.len() as u64;
        let content = Blake3Digest::from_raw_nar(nar);
        let active = Arc::new(AtomicU64::new(0));
        let gate = Arc::new(
            ServeGate::new(
                ServeBudget {
                    max_serve_duration: Duration::from_secs(2),
                    ..budget(size, size)
                },
                Arc::new(store_path_supplier(&root, nar)),
                TaskSupervisorHandle::disconnected(),
            )
            .with_serve_concurrency(1, active.clone()),
        );
        let ServeCountAcquire::Admitted(permit) = gate.try_acquire_serve_count() else {
            panic!("first stream must be admitted");
        };
        let (started, observed) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        *PAUSED_DUMP.lock().unwrap() = Some(PausedDump {
            path: root,
            started,
            release: wait,
        });
        let request = RequestThenCapture::new(&content, peer_fabric::ACCEPT_RAW);
        let permit = Arc::new(permit);
        tokio::time::timeout(
            Duration::from_secs(10),
            serve_stream_with_permit(request, gate.clone(), test_peer(), Some(permit.clone())),
        )
        .await
        .expect("stream deadline must still fire while the worker is blocked");
        drop(permit); // The accept loop releases its reference when the stream ends.
        observed.try_recv().expect("dump started before timeout");
        let full = matches!(gate.try_acquire_serve_count(), ServeCountAcquire::Full);
        let reserved = gate.inflight_bytes.load(Ordering::Acquire);
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while active.load(Ordering::Acquire) != 0
                || gate.inflight_bytes.load(Ordering::Acquire) != 0
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both reservations must release after the worker exits");
        assert_eq!(
            (full, reserved),
            (true, size),
            "a timed-out dump is still running and must retain both reservations"
        );
    }

    /// A DECLINED (Busy) store-path serve performs ZERO filesystem production: the in-flight
    /// ceiling is below the declared size, so the very first request is declined at the CAS
    /// reserve, and the store path is never walked. The dump counter pins the serve-branch
    /// call site; the read-byte counter catches eager production ANYWHERE in-process (e.g. a
    /// regression that moves the dump back into the plan).
    ///
    /// MUTATION: produce the dump in the probe, the plan, or anywhere before the admit gates
    /// and either the dump counter or the read-byte delta reddens - exactly the eager-probe
    /// bug this guards against.
    #[tokio::test]
    async fn a_busy_declined_store_path_serve_performs_zero_filesystem_production() {
        // /proc/self/io includes all test threads, including unrelated disk cache
        // tests. Isolate this request while still measuring every worker it uses.
        const CHILD: &str = "FABRIC_LIBP2P_BUSY_SERVE_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "nar::tests::a_busy_declined_store_path_serve_performs_zero_filesystem_production",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && stdout.contains("1 passed"),
                "isolated serve check failed: {stdout} {}",
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        let _guard = DUMP_COUNTER_LOCK.lock().await;
        let (root, nar) = small_store_tree();
        let content = Blake3Digest::from_raw_nar(&nar);
        let gate = Arc::new(ServeGate::new(
            budget(1 << 21, nar.len() as u64 - 1),
            Arc::new(store_path_supplier(&root, &nar)),
            TaskSupervisorHandle::disconnected(),
        ));
        let dumps_before = STORE_PATH_DUMP_CALLS.load(Ordering::Relaxed);
        let rchar_before = read_rchar();

        let request = RequestThenCapture::new(&content, peer_fabric::ACCEPT_RAW);
        let wire = Arc::clone(&request.written);
        serve_stream(request, Arc::clone(&gate), test_peer()).await;
        assert_eq!(
            wire.lock().unwrap().as_slice(),
            [STATUS_DECLINED, DeclineReason::Busy.wire()],
            "a request whose declared size exceeds the in-flight ceiling is declined Busy"
        );
        assert_eq!(
            STORE_PATH_DUMP_CALLS.load(Ordering::Relaxed),
            dumps_before,
            "a declined serve must perform zero filesystem production - the store path was \
             walked for a request that received Busy"
        );
        if let Some((before, after)) = rchar_before.zip(read_rchar()) {
            assert!(
                after - before < 128 * 1024,
                "a declined serve read {} B of file contents: production must happen only on \
                 the admitted serve",
                after - before
            );
        }
        assert_eq!(gate.counters().declined_busy, 1);
        assert_eq!(gate.inflight_bytes.load(Ordering::Acquire), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An admitted store-path serve dumps the store path EXACTLY ONCE, after admission, and
    /// charges ONE regeneration pass of `declared_size` bytes (never the two-pass
    /// [`SERVE_DUMP_PASSES`] ceiling of the process path - the walk's bytes are reused for
    /// proof and body).
    ///
    /// MUTATION: skip the charge (the pre-fix behaviour, where the regenerated bytes skipped
    /// the process-path derive charge) and `charges() == 1` reddens; charge two passes and
    /// `last_dumps() == 1` reddens.
    #[tokio::test]
    async fn an_admitted_store_path_serve_dumps_once_and_charges_one_regeneration() {
        let _guard = DUMP_COUNTER_LOCK.lock().await;
        let (root, nar) = small_store_tree();
        let content = Blake3Digest::from_raw_nar(&nar);
        let admission = Arc::new(CountingAdmission::new(true));
        let gate = Arc::new(
            ServeGate::new(
                budget(1 << 21, 1 << 30),
                Arc::new(store_path_supplier(&root, &nar)),
                TaskSupervisorHandle::disconnected(),
            )
            .with_derive_admission(admission.clone() as Arc<dyn ServeDeriveAdmission>),
        );
        let dumps_before = STORE_PATH_DUMP_CALLS.load(Ordering::Relaxed);

        let request = RequestThenCapture::new(&content, peer_fabric::ACCEPT_RAW);
        let wire = Arc::clone(&request.written);
        serve_stream(request, Arc::clone(&gate), test_peer()).await;
        let wire = wire.lock().unwrap().clone();
        assert_eq!(
            wire[0], STATUS_NAR,
            "an admitted store path is served, not declined"
        );
        assert_eq!(wire[1], WireCodec::Raw.wire());
        assert_eq!(
            u64::from_le_bytes(wire[2..10].try_into().unwrap()),
            nar.len() as u64,
            "the response declares the verified NAR size"
        );
        assert_eq!(
            STORE_PATH_DUMP_CALLS.load(Ordering::Relaxed),
            dumps_before + 1
        );
        assert_eq!(admission.charges(), 1);
        assert_eq!(
            admission.last_dumps(),
            1,
            "the in-process dump charges ONE regeneration pass, not the two-pass ceiling"
        );
        assert_eq!(admission.last_bytes(), nar.len() as u64);
        assert_eq!(gate.counters().admitted, 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A store-path serve whose store path no longer matches the DECLARED (index-verified)
    /// size fails closed as `SupplyFailed`: the exactness check turns a changed tree into a
    /// decline instead of wrong bytes on the wire. The walk ran (it was admitted and
    /// charged), so this also pins that the charge precedes production and is never refunded.
    #[tokio::test]
    async fn a_store_path_that_outgrew_its_declared_size_declines_supply_failed() {
        let _guard = DUMP_COUNTER_LOCK.lock().await;
        let (root, nar) = small_store_tree();
        let content = Blake3Digest::from_raw_nar(&nar);
        // The probe LIES: it declares one byte more than the tree dumps to.
        let lying_root = root.clone();
        let probe = OneProbe {
            content,
            declared_size: nar.len() as u64 + 1,
            make: Box::new(move || ProbedSource::StorePath(lying_root.clone())),
        };
        let admission = Arc::new(CountingAdmission::new(true));
        let gate = Arc::new(
            ServeGate::new(
                budget(1 << 21, 1 << 30),
                Arc::new(CatalogNarSupplier::new(probe, "unused-helper")),
                TaskSupervisorHandle::disconnected(),
            )
            .with_derive_admission(admission.clone() as Arc<dyn ServeDeriveAdmission>),
        );
        let dumps_before = STORE_PATH_DUMP_CALLS.load(Ordering::Relaxed);

        let request = RequestThenCapture::new(&content, peer_fabric::ACCEPT_RAW);
        let wire = Arc::clone(&request.written);
        serve_stream(request, Arc::clone(&gate), test_peer()).await;
        assert_eq!(
            wire.lock().unwrap().as_slice(),
            [STATUS_DECLINED, DeclineReason::SupplyFailed.wire()],
            "a size disagreement is a supply failure, never wrong bytes on the wire"
        );
        assert_eq!(
            STORE_PATH_DUMP_CALLS.load(Ordering::Relaxed),
            dumps_before + 1
        );
        assert_eq!(
            admission.charges(),
            1,
            "the walk was admitted and charged, never refunded"
        );
        assert_eq!(gate.counters().declined_supply_failed, 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A store-path request with an EMPTY accept mask is declined at codec negotiation -
    /// BEFORE the walk or the charge - so the cheap-33-byte-probe global-exhaustion vector
    /// stays closed on the in-process path too.
    ///
    /// MUTATION: move the charge (or the dump) ahead of codec negotiation and the accept=0
    /// request's `charges() == 0` reddens.
    #[tokio::test]
    async fn a_no_codec_store_path_request_charges_and_dumps_nothing() {
        let _guard = DUMP_COUNTER_LOCK.lock().await;
        let (root, nar) = small_store_tree();
        let content = Blake3Digest::from_raw_nar(&nar);
        let admission = Arc::new(CountingAdmission::new(true));
        let gate = Arc::new(
            ServeGate::new(
                budget(1 << 21, 1 << 30),
                Arc::new(store_path_supplier(&root, &nar)),
                TaskSupervisorHandle::disconnected(),
            )
            .with_derive_admission(admission.clone() as Arc<dyn ServeDeriveAdmission>),
        );
        let dumps_before = STORE_PATH_DUMP_CALLS.load(Ordering::Relaxed);

        let request = RequestThenCapture::new(&content, 0);
        let wire = Arc::clone(&request.written);
        serve_stream(request, Arc::clone(&gate), test_peer()).await;
        assert_eq!(
            wire.lock().unwrap().as_slice(),
            [STATUS_DECLINED, DeclineReason::NoCommonCodec.wire()]
        );
        assert_eq!(admission.charges(), 0);
        assert_eq!(STORE_PATH_DUMP_CALLS.load(Ordering::Relaxed), dumps_before);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Accept exactly `write_budget` response bytes, then model a live consumer whose socket
    /// window never advances. The shared flag makes the test observe real pass-2 socket
    /// backpressure rather than merely assuming a Pending write was reached.
    struct RequestThenBudgetedWrite {
        request: [u8; 33],
        read_pos: usize,
        tail: Option<tokio::sync::oneshot::Receiver<u8>>,
        write_budget: usize,
        written: Arc<std::sync::Mutex<Vec<u8>>>,
        write_blocked: Arc<AtomicBool>,
    }

    impl RequestThenBudgetedWrite {
        fn new(content: &Blake3Digest, write_budget: usize) -> Self {
            let mut request = [0u8; 33];
            request[..32].copy_from_slice(content.as_bytes());
            request[32] = peer_fabric::ACCEPT_RAW;
            Self {
                request,
                read_pos: 0,
                tail: None,
                write_budget,
                written: Arc::new(std::sync::Mutex::new(Vec::new())),
                write_blocked: Arc::new(AtomicBool::new(false)),
            }
        }
    }

    impl AsyncRead for RequestThenBudgetedWrite {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            if self.read_pos < self.request.len() && !buf.is_empty() {
                let start = self.read_pos;
                let count = (self.request.len() - start).min(buf.len());
                buf[..count].copy_from_slice(&self.request[start..start + count]);
                self.read_pos += count;
                Poll::Ready(Ok(count))
            } else if let Some(rx) = &mut self.tail {
                let byte = std::task::ready!(std::future::Future::poll(Pin::new(rx), cx)).unwrap();
                self.tail = None;
                buf[0] = byte;
                Poll::Ready(Ok(1))
            } else {
                Poll::Pending
            }
        }
    }

    impl AsyncWrite for RequestThenBudgetedWrite {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            if self.write_budget == 0 {
                self.write_blocked.store(true, Ordering::Release);
                return Poll::Pending;
            }
            let count = self.write_budget.min(buf.len());
            self.written
                .lock()
                .unwrap()
                .extend_from_slice(&buf[..count]);
            self.write_budget -= count;
            Poll::Ready(Ok(count))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            if self.write_budget == 0 {
                self.write_blocked.store(true, Ordering::Release);
                Poll::Pending
            } else {
                Poll::Ready(Ok(()))
            }
        }

        fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            if self.write_budget == 0 {
                self.write_blocked.store(true, Ordering::Release);
                Poll::Pending
            } else {
                Poll::Ready(Ok(()))
            }
        }
    }

    struct ProcessServeProbe {
        wire: Vec<u8>,
        invocations: u64,
        inflight_after: u64,
        active_jobs_after: usize,
        observations: Vec<ServeObservation>,
        counters: ServeCounters,
        serve_elapsed: Duration,
    }

    /// The two-pass process serves below assert outcomes (wire, counters, observations,
    /// cleanup), never the absolute deadline itself; the deadline tests use their own fixture.
    /// Two `sh` passes plus Bao hashing take seconds on a loaded host, so a tight deadline here
    /// would cut a healthy serve short. The deadline is set out of reach of the wait below, so a
    /// serve that ends at all ended on its own outcome, not on the deadline.
    const TWO_PASS_SERVE_DEADLINE: Duration = Duration::from_secs(600);
    const TWO_PASS_SERVE_WAIT: Duration = Duration::from_secs(30);

    async fn run_two_pass_process_serve(
        announced: &[u8],
        pass1: &[u8],
        pass2: &[u8],
        nonzero_pass: Option<u64>,
    ) -> ProcessServeProbe {
        run_two_pass_process_serve_with_close_race(
            announced,
            pass1,
            pass2,
            nonzero_pass,
            false,
            None,
        )
        .await
    }

    async fn run_two_pass_process_serve_with_close_race(
        announced: &[u8],
        pass1: &[u8],
        pass2: &[u8],
        nonzero_pass: Option<u64>,
        close_completion_race: bool,
        fail_after_response_bytes: Option<usize>,
    ) -> ProcessServeProbe {
        run_process_serve_configured(
            announced,
            pass1,
            pass2,
            nonzero_pass,
            close_completion_race,
            fail_after_response_bytes,
            peer_fabric::ACCEPT_RAW,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_process_serve_configured(
        announced: &[u8],
        pass1: &[u8],
        pass2: &[u8],
        nonzero_pass: Option<u64>,
        close_completion_race: bool,
        fail_after_response_bytes: Option<usize>,
        accept: u8,
        inline_buffer_max: Option<u64>,
    ) -> ProcessServeProbe {
        process_serve_in(
            announced,
            pass1,
            pass2,
            nonzero_pass,
            close_completion_race,
            fail_after_response_bytes,
            accept,
            inline_buffer_max,
            None,
        )
        .await
    }

    #[tokio::test]
    async fn persisted_outboard_survives_new_gate_and_skips_first_dump() {
        let dir = unique_temp("bao-restart");
        std::fs::create_dir(&dir).unwrap();
        let body = vec![31; 131073];
        let serve = |admit| {
            process_serve_in(
                &body,
                &body,
                &body,
                None,
                false,
                None,
                peer_fabric::ACCEPT_RAW_AND_LZ4,
                Some(65536),
                Some((dir.clone(), admit)),
            )
        };
        let cold = serve(true).await;
        let warm = serve(true).await;
        assert_eq!(cold.invocations, 2);
        assert_eq!(warm.invocations, 1, "warm serve repeated proof dump");
        assert_eq!(cold.wire, warm.wire);
        assert_eq!(warm.observations[0].pass1_bytes, 0);
        let blocked = serve(false).await;
        assert_eq!(blocked.invocations, 0);
        assert_eq!(blocked.wire, [STATUS_DECLINED, DeclineReason::Busy.wire()]);
        let mut stale = body.clone();
        stale[65536] ^= 1;
        let changed = process_serve_in(
            &body,
            &stale,
            &stale,
            None,
            false,
            None,
            peer_fabric::ACCEPT_RAW_AND_LZ4,
            Some(65536),
            Some((dir.clone(), true)),
        )
        .await;
        assert_eq!(changed.invocations, 1);
        assert!(changed.observations.is_empty());
        assert!(!changed.wire.ends_with(nar_v4::COMPLETE_MARKER));
        assert_eq!(changed.active_jobs_after, 0);
        let root = bao_tree::blake3::hash(&body);
        let path = crate::proof_cache::slot(&dir, root);
        let original = std::fs::read(&path).unwrap();
        assert!(
            crate::proof_cache::load(&path, bao_tree::blake3::hash(&stale), body.len() as u64)
                .is_none()
        );
        assert!(crate::proof_cache::load(&path, root, body.len() as u64 + 1).is_none());
        for i in [0, 8, original.len() - 1] {
            let mut damaged = original.clone();
            damaged[i] ^= 1;
            std::fs::write(&path, damaged).unwrap();
            let recovered = serve(true).await;
            assert_eq!(recovered.invocations, 2);
            assert_eq!(recovered.wire, cold.wire);
            assert_eq!(std::fs::read(&path).unwrap(), original);
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!(serve(true).await.invocations, 2);
        #[cfg(unix)]
        {
            let other = dir.join("other");
            std::fs::rename(&path, &other).unwrap();
            std::os::unix::fs::symlink(&other, &path).unwrap();
            assert!(crate::proof_cache::load(&path, root, body.len() as u64).is_none());
            assert_eq!(serve(true).await.invocations, 2);
            assert!(!path.is_symlink());
            assert_eq!(std::fs::read(other).unwrap(), original);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    async fn process_serve_in(
        announced: &[u8],
        pass1: &[u8],
        pass2: &[u8],
        nonzero_pass: Option<u64>,
        close_completion_race: bool,
        fail_after_response_bytes: Option<usize>,
        accept: u8,
        inline_buffer_max: Option<u64>,
        cache: Option<(PathBuf, bool)>,
    ) -> ProcessServeProbe {
        let counter = unique_temp("nar4-pass-counter");
        let pass1_path = unique_temp("nar4-pass1");
        let pass2_path = unique_temp("nar4-pass2");
        let _ = std::fs::remove_file(&counter);
        std::fs::write(&pass1_path, pass1).unwrap();
        std::fs::write(&pass2_path, pass2).unwrap();
        let content = Blake3Digest::from_raw_nar(announced);
        let fail_pass = nonzero_pass.unwrap_or(0);
        let script = format!(
            "n=$(cat \"$1\" 2>/dev/null || printf 0); n=$((n + 1)); \
             printf %s \"$n\" > \"$1\"; \
             if [ \"$n\" -eq 1 ]; then cat \"$2\"; else cat \"$3\"; fi; \
             if [ \"$n\" -eq {fail_pass} ]; then exit 7; fi"
        );
        let counter_arg = counter.clone();
        let pass1_arg = pass1_path.clone();
        let pass2_arg = pass2_path.clone();
        let probe = OneProbe {
            content,
            declared_size: announced.len() as u64,
            make: Box::new(move || ProbedSource::Process {
                program: PathBuf::from("sh"),
                args: vec![
                    OsString::from("-c"),
                    OsString::from(script.clone()),
                    OsString::from("nar4-two-pass-test"),
                    counter_arg.clone().into_os_string(),
                    pass1_arg.clone().into_os_string(),
                    pass2_arg.clone().into_os_string(),
                ],
            }),
        };
        let supervisor = TaskSupervisor::new();
        let (observation_tx, mut observation_rx) = tokio::sync::mpsc::channel(2);
        let max_nar = (announced.len() as u64).max(1 << 20);
        let mut gate = ServeGate::new(
            ServeBudget {
                max_nar_bytes_uncompressed_nar: max_nar,
                max_inflight_bytes_uncompressed_nar: 1 << 30,
                max_serve_duration: TWO_PASS_SERVE_DEADLINE,
            },
            Arc::new(CatalogNarSupplier::new(probe, "unused-helper")),
            supervisor.handle(),
        )
        .with_inline_pass1_buffer_max(inline_buffer_max)
        .with_observations(observation_tx);
        if let Some((dir, admit)) = cache {
            let lock = crate::persist::StateDirLock::acquire(&dir).unwrap();
            gate.proof_dir = Some((dir, Arc::new(lock)));
            gate = gate.with_derive_admission(Arc::new(CountingAdmission::new(admit)));
        }
        let gate = Arc::new(gate);
        let mut mock = RequestThenCapture::new(&content, accept);
        if close_completion_race {
            mock = mock.with_close_completion_race();
        }
        if let Some(limit) = fail_after_response_bytes {
            mock = mock.with_write_failure_after(limit);
        }
        let captured = Arc::clone(&mock.written);
        let serve_started = std::time::Instant::now();
        tokio::time::timeout(
            TWO_PASS_SERVE_WAIT,
            serve_stream(mock, Arc::clone(&gate), test_peer()),
        )
        .await
        .expect(
            "process serve must end on its own outcome; it is still running long before its \
             absolute deadline, so a terminal path is waiting for the deadline instead of unwinding",
        );
        let serve_elapsed = serve_started.elapsed();
        tokio::time::timeout(TWO_PASS_SERVE_WAIT, async {
            while supervisor.process_jobs().active_len() != 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("every started pass is child-free after serve completion");
        let invocations = std::fs::read_to_string(&counter)
            .ok()
            .and_then(|raw| raw.parse().ok())
            .unwrap_or(0);
        let mut observations = Vec::new();
        while let Ok(observation) = observation_rx.try_recv() {
            observations.push(observation);
        }
        let result = ProcessServeProbe {
            wire: captured.lock().unwrap().clone(),
            invocations,
            inflight_after: gate.inflight_bytes.load(Ordering::Acquire),
            active_jobs_after: supervisor.process_jobs().active_len(),
            observations,
            counters: gate.counters(),
            serve_elapsed,
        };
        let _ = std::fs::remove_file(counter);
        let _ = std::fs::remove_file(pass1_path);
        let _ = std::fs::remove_file(pass2_path);
        result
    }

    fn assert_process_serve_cleaned(result: &ProcessServeProbe) {
        assert_eq!(result.inflight_after, 0, "reservation released");
        assert_eq!(result.active_jobs_after, 0, "all process groups reaped");
    }

    struct RemoveTestFiles(Vec<PathBuf>);

    impl Drop for RemoveTestFiles {
        fn drop(&mut self) {
            for path in &self.0 {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    fn process_exists(pid: u32) -> bool {
        PathBuf::from(format!("/proc/{pid}")).exists()
    }

    async fn wait_for_process_cleanup(supervisor: &TaskSupervisor, gate: &ServeGate, pids: &[u32]) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if supervisor.process_jobs().active_len() == 0
                    && gate.inflight_bytes.load(Ordering::Acquire) == 0
                    && pids.iter().all(|pid| !process_exists(*pid))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("process groups, registry entry, and reservation clean up");
    }

    struct BackpressuredProcessFixture {
        _files: RemoveTestFiles,
        content: Blake3Digest,
        raw_size: usize,
        counter: PathBuf,
        pass2_pid: PathBuf,
        pass2_grandchild: PathBuf,
        gate: Arc<ServeGate>,
        supervisor: TaskSupervisor,
    }

    fn backpressured_process_fixture(
        max_serve_duration: Duration,
        pass_delay: &str,
    ) -> BackpressuredProcessFixture {
        let body_path = unique_temp("nar4-backpressure-body");
        let counter = unique_temp("nar4-backpressure-counter");
        let pass2_pid = unique_temp("nar4-backpressure-pass2-pid");
        let pass2_grandchild = unique_temp("nar4-backpressure-pass2-grandchild");
        let body = (0..((INLINE_PASS1_BUFFER_MAX as usize) + (64 * 1024)))
            .map(|index| (index as u8).wrapping_mul(17))
            .collect::<Vec<_>>();
        std::fs::write(&body_path, &body).unwrap();
        let content = Blake3Digest::from_raw_nar(&body);
        let script = format!(
            "n=$(cat \"$1\" 2>/dev/null || printf 0); n=$((n + 1)); printf %s \"$n\" > \"$1\"; \
             sleep {pass_delay}; \
             if [ \"$n\" -eq 1 ]; then cat \"$2\"; exit $?; fi; \
             printf %s $$ > \"$3\"; sleep 1000 & child=$!; printf %s \"$child\" > \"$4\"; \
             cat \"$2\"; wait"
        );
        let counter_arg = counter.clone();
        let body_arg = body_path.clone();
        let pid_arg = pass2_pid.clone();
        let grandchild_arg = pass2_grandchild.clone();
        let probe = OneProbe {
            content,
            declared_size: body.len() as u64,
            make: Box::new(move || ProbedSource::Process {
                program: PathBuf::from("sh"),
                args: vec![
                    OsString::from("-c"),
                    OsString::from(script.clone()),
                    OsString::from("nar4-backpressure"),
                    counter_arg.clone().into_os_string(),
                    body_arg.clone().into_os_string(),
                    pid_arg.clone().into_os_string(),
                    grandchild_arg.clone().into_os_string(),
                ],
            }),
        };
        let supervisor = TaskSupervisor::new();
        let gate = Arc::new(ServeGate::new(
            ServeBudget {
                max_nar_bytes_uncompressed_nar: 8 * 1024 * 1024,
                max_inflight_bytes_uncompressed_nar: 8 * 1024 * 1024,
                max_serve_duration,
            },
            Arc::new(CatalogNarSupplier::new(probe, "unused-helper")),
            supervisor.handle(),
        ));
        BackpressuredProcessFixture {
            _files: RemoveTestFiles(vec![
                body_path,
                counter.clone(),
                pass2_pid.clone(),
                pass2_grandchild.clone(),
            ]),
            content,
            raw_size: body.len(),
            counter,
            pass2_pid,
            pass2_grandchild,
            gate,
            supervisor,
        }
    }

    async fn observe_backpressured_pass2(
        fixture: &BackpressuredProcessFixture,
        blocked: &AtomicBool,
    ) -> (u32, u32) {
        // Liveness bound only: callers assert their own timing against the serve deadline.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let pid = std::fs::read_to_string(&fixture.pass2_pid)
                    .ok()
                    .and_then(|value| value.trim().parse::<u32>().ok());
                let grandchild = std::fs::read_to_string(&fixture.pass2_grandchild)
                    .ok()
                    .and_then(|value| value.trim().parse::<u32>().ok());
                if let (Some(pid), Some(grandchild)) = (pid, grandchild)
                    && blocked.load(Ordering::Acquire)
                    && fixture.supervisor.process_jobs().active_len() != 0
                {
                    break (pid, grandchild);
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("pass 2 reaches measured socket backpressure with live descendants")
    }

    #[tokio::test]
    async fn bounded_process_serve_spawns_once_and_delivers_authenticated_nar() {
        assert_eq!(INLINE_PASS1_BUFFER_MAX, 4 * 1024 * 1024);

        // Multi-leaf NAR well under 4 MiB, tested with all three supported codecs.
        let small: Vec<u8> = (0..((2 * 64 * 1024) + 19))
            .map(|i| (i % 251) as u8)
            .collect();
        for (accept, expected_codec) in [
            (peer_fabric::ACCEPT_RAW, WireCodec::Raw),
            (ACCEPT_RAW_AND_ZSTD, WireCodec::Zstd),
            (peer_fabric::ACCEPT_RAW_AND_LZ4, WireCodec::Lz4),
        ] {
            let result = run_process_serve_configured(
                &small,
                &small,
                &small,
                None,
                false,
                None,
                accept,
                Some(INLINE_PASS1_BUFFER_MAX),
            )
            .await;
            assert_eq!(
                result.invocations, 1,
                "a process source <= INLINE_PASS1_BUFFER_MAX must spawn the child exactly once"
            );
            assert_eq!(result.wire.first(), Some(&STATUS_NAR));
            assert_eq!(result.wire.get(1), Some(&expected_codec.wire()));
            let content = Blake3Digest::from_raw_nar(&small);
            let mut wire = futures::io::Cursor::new(result.wire.clone());
            assert_eq!(
                read_response_streamed_since(
                    &mut wire,
                    Some(SignedNarSize::from_verified_narinfo(small.len() as u64)),
                    IDLE,
                    &content,
                    std::time::Instant::now(),
                    accept,
                )
                .await
                .expect("single-pass buffered /nar/4 response authenticates")
                .bytes,
                small
            );
            let [observation] = result.observations.as_slice() else {
                panic!(
                    "expected one observation, got {}",
                    result.observations.len()
                );
            };
            assert_eq!(observation.pass1_bytes, small.len() as u64);
            assert_eq!(observation.pass2_bytes, small.len() as u64);
            assert_eq!(observation.selected_codec, expected_codec);
            observation.wire.validate().unwrap();
            assert_eq!(result.counters.admitted, 1);
            assert_process_serve_cleaned(&result);
        }

        // Exact-boundary 4 MiB NAR still takes the single-pass buffered path (1 spawn).
        let at_limit: Vec<u8> = (0..(INLINE_PASS1_BUFFER_MAX as usize))
            .map(|i| (i as u8).wrapping_mul(13))
            .collect();
        let boundary = run_process_serve_configured(
            &at_limit,
            &at_limit,
            &at_limit,
            None,
            false,
            None,
            peer_fabric::ACCEPT_RAW,
            Some(INLINE_PASS1_BUFFER_MAX),
        )
        .await;
        assert_eq!(
            boundary.invocations, 1,
            "an exact-boundary 4 MiB process source must spawn exactly once"
        );
        let boundary_content = Blake3Digest::from_raw_nar(&at_limit);
        let mut boundary_wire = futures::io::Cursor::new(boundary.wire.clone());
        assert_eq!(
            read_response_streamed(
                &mut boundary_wire,
                Some(SignedNarSize::from_verified_narinfo(at_limit.len() as u64)),
                IDLE,
                &boundary_content,
            )
            .await
            .expect("exact-boundary 4 MiB response authenticates"),
            at_limit
        );
        assert_process_serve_cleaned(&boundary);

        // Pass-1 overrun on a buffered serve fails closed before STATUS_NAR with 1 spawn.
        let mut overrun = small.clone();
        overrun.push(0xff);
        let failed = run_process_serve_configured(
            &small,
            &overrun,
            &small,
            None,
            false,
            None,
            peer_fabric::ACCEPT_RAW,
            Some(INLINE_PASS1_BUFFER_MAX),
        )
        .await;
        assert_eq!(failed.invocations, 1);
        assert!(
            failed.wire.is_empty(),
            "buffered pass1 overrun must fail before STATUS_NAR"
        );
        assert!(failed.observations.is_empty());
        assert_process_serve_cleaned(&failed);
    }

    #[tokio::test]
    async fn process_serve_above_inline_buffer_max_spawns_twice_and_catches_pass2_divergence() {
        let threshold: u64 = 64 * 1024;

        // Above threshold with honest replay -> 2 spawns and exact authenticated delivery.
        let over: Vec<u8> = (0..((threshold as usize) + 17))
            .map(|i| (i as u8).wrapping_mul(29))
            .collect();
        let honest = run_process_serve_configured(
            &over,
            &over,
            &over,
            None,
            false,
            None,
            peer_fabric::ACCEPT_RAW,
            Some(threshold),
        )
        .await;
        assert_eq!(
            honest.invocations, 2,
            "a process source > inline_buffer_max must use two-pass streaming (2 spawns)"
        );
        let content = Blake3Digest::from_raw_nar(&over);
        let mut wire = futures::io::Cursor::new(honest.wire.clone());
        assert_eq!(
            read_response_streamed(
                &mut wire,
                Some(SignedNarSize::from_verified_narinfo(over.len() as u64)),
                IDLE,
                &content
            )
            .await
            .expect("two-pass response above threshold authenticates"),
            over
        );
        assert_process_serve_cleaned(&honest);

        // Above threshold with Pass-2 divergence -> 2 spawns and Bao catches the mutation.
        let mut diverged = over.clone();
        diverged[threshold as usize] ^= 1;
        let caught = run_process_serve_configured(
            &over,
            &over,
            &diverged,
            None,
            false,
            None,
            peer_fabric::ACCEPT_RAW,
            Some(threshold),
        )
        .await;
        assert_eq!(caught.invocations, 2);
        assert_eq!(caught.wire.first(), Some(&STATUS_NAR));
        assert!(
            !caught.wire.ends_with(nar_v4::COMPLETE_MARKER),
            "pass2 divergence above threshold must never emit COMPLETE"
        );
        let mut bad_wire = futures::io::Cursor::new(caught.wire.clone());
        assert!(
            read_response_streamed(
                &mut bad_wire,
                Some(SignedNarSize::from_verified_narinfo(over.len() as u64)),
                IDLE,
                &content
            )
            .await
            .is_err(),
            "client must reject diverged pass2 stream"
        );
        assert_process_serve_cleaned(&caught);

        // Real default threshold boundary: 4 MiB + 1 byte spawns twice.
        let over_default: Vec<u8> = (0..((INLINE_PASS1_BUFFER_MAX as usize) + 1))
            .map(|i| (i as u8).wrapping_mul(7))
            .collect();
        let real_boundary = run_process_serve_configured(
            &over_default,
            &over_default,
            &over_default,
            None,
            false,
            None,
            peer_fabric::ACCEPT_RAW,
            Some(INLINE_PASS1_BUFFER_MAX),
        )
        .await;
        assert_eq!(
            real_boundary.invocations, 2,
            "a process source of INLINE_PASS1_BUFFER_MAX + 1 must spawn twice"
        );
        assert_process_serve_cleaned(&real_boundary);
    }

    #[tokio::test]
    async fn process_v4_success_invokes_exactly_two_equal_replays() {
        let body = vec![0x31; (64 * 1024) + 17];
        let result = run_two_pass_process_serve(&body, &body, &body, None).await;
        assert_eq!(result.invocations, 2);
        let content = Blake3Digest::from_raw_nar(&body);
        let mut wire = futures::io::Cursor::new(result.wire.clone());
        assert_eq!(
            read_response_streamed(
                &mut wire,
                Some(SignedNarSize::from_verified_narinfo(body.len() as u64)),
                IDLE,
                &content
            )
            .await
            .unwrap(),
            body
        );
        assert_process_serve_cleaned(&result);
    }

    #[tokio::test]
    async fn process_observation_emits_once_after_success_and_never_on_failure() {
        let body = vec![0x29; (64 * 1024) + 9];
        let success = run_two_pass_process_serve(&body, &body, &body, None).await;
        let [observation] = success.observations.as_slice() else {
            panic!(
                "one successful COMPLETE+FIN must emit exactly one observation, got {}",
                success.observations.len()
            );
        };
        assert_eq!(observation.content, Blake3Digest::from_raw_nar(&body));
        assert_eq!(observation.pass1_bytes, body.len() as u64);
        assert_eq!(observation.pass2_bytes, body.len() as u64);
        assert!(observation.proof_preparation_ns > 0);
        assert!(observation.total_serve_ns >= observation.proof_preparation_ns);
        observation.wire.validate().unwrap();

        let failed = run_two_pass_process_serve(&body, &body[..body.len() - 1], &body, None).await;
        assert!(
            failed.observations.is_empty(),
            "pass-1 failure before STATUS_NAR must not emit a successful observation"
        );
    }

    #[tokio::test]
    async fn clean_fin_wins_simultaneous_request_half_close_and_records_success() {
        let body = vec![0x2a; (64 * 1024) + 11];
        let result =
            run_two_pass_process_serve_with_close_race(&body, &body, &body, None, true, None).await;
        assert_eq!(result.invocations, 2);
        assert!(
            result.wire.ends_with(nar_v4::COMPLETE_MARKER),
            "the response completed before the requester closed its request half"
        );
        assert_eq!(
            result.observations.len(),
            1,
            "a clean response FIN must not be reclassified as consumer hangup"
        );
        assert_process_serve_cleaned(&result);
    }

    #[tokio::test]
    async fn process_transport_failure_is_not_counted_as_served_or_supply_failed() {
        let body = vec![0x2b; 4096];
        let result =
            run_two_pass_process_serve_with_close_race(&body, &body, &body, None, false, Some(0))
                .await;
        assert_eq!(
            result.invocations, 1,
            "header write fails before pass 2 starts"
        );
        assert_eq!(result.counters.admitted, 0);
        assert_eq!(
            result.counters.declined_supply_failed, 0,
            "a peer/socket failure is not a supplier failure"
        );
        assert!(result.observations.is_empty());
        assert_process_serve_cleaned(&result);
    }

    #[tokio::test]
    async fn process_mid_body_transport_failure_unwinds_before_the_serve_deadline() {
        let body = vec![0x2c; (3 * 64 * 1024) + 17];
        let failure_after = nar_v4::NarV4WireAccounting::RESPONSE_HEADER_BYTES as usize + 1024;
        let result = run_two_pass_process_serve_with_close_race(
            &body,
            &body,
            &body,
            None,
            false,
            Some(failure_after),
        )
        .await;

        assert_eq!(result.invocations, 2, "the socket fails during pass 2");
        assert_eq!(result.wire.len(), failure_after);
        assert!(
            !result.wire.ends_with(nar_v4::COMPLETE_MARKER),
            "a failed socket must never receive COMPLETE"
        );
        // Generous for a loaded host (about 1.5 s observed at load 30+), yet far below the
        // serve deadline: a socket failure must unwind on its own, not wait for anything.
        assert!(
            result.serve_elapsed < Duration::from_secs(10),
            "socket failure took {:?}, so the serve waited on something instead of unwinding",
            result.serve_elapsed
        );
        assert_eq!(result.counters.admitted, 0);
        assert_eq!(result.counters.declined_supply_failed, 0);
        assert!(result.observations.is_empty());
        assert_process_serve_cleaned(&result);
    }

    #[tokio::test]
    async fn process_v4_pass1_short_emits_no_status() {
        let body = vec![0x32; 4096];
        let result = run_two_pass_process_serve(&body, &body[..body.len() - 1], &body, None).await;
        assert_eq!(result.invocations, 1);
        assert!(result.wire.is_empty(), "pass1 failure must precede status");
        assert_process_serve_cleaned(&result);
    }

    #[tokio::test]
    async fn process_v4_pass1_long_emits_no_status() {
        let body = vec![0x33; 4096];
        let mut long = body.clone();
        long.push(1);
        let result = run_two_pass_process_serve(&body, &long, &body, None).await;
        assert_eq!(result.invocations, 1);
        assert!(result.wire.is_empty(), "pass1 overrun must precede status");
        assert_process_serve_cleaned(&result);
    }

    #[tokio::test]
    async fn process_v4_pass1_nonzero_after_exact_emits_no_status() {
        let body = vec![0x34; 4096];
        let result = run_two_pass_process_serve(&body, &body, &body, Some(1)).await;
        assert_eq!(result.invocations, 1);
        assert!(
            result.wire.is_empty(),
            "pass1 exit status is checked before status"
        );
        assert_process_serve_cleaned(&result);
    }

    async fn assert_pass2_terminal_failure(pass2: Vec<u8>, nonzero_pass: Option<u64>) {
        let body = vec![0x35; (64 * 1024) + 17];
        let result = run_two_pass_process_serve(&body, &body, &pass2, nonzero_pass).await;
        assert_eq!(result.invocations, 2);
        assert_eq!(result.wire.first(), Some(&STATUS_NAR));
        assert!(
            !result.wire.ends_with(nar_v4::COMPLETE_MARKER),
            "a failed pass2 must never emit COMPLETE"
        );
        let content = Blake3Digest::from_raw_nar(&body);
        let mut wire = futures::io::Cursor::new(result.wire.clone());
        assert!(
            read_response_streamed(
                &mut wire,
                Some(SignedNarSize::from_verified_narinfo(body.len() as u64)),
                IDLE,
                &content
            )
            .await
            .is_err(),
            "terminally failed pass2 must not complete the fetch"
        );
        assert_process_serve_cleaned(&result);
    }

    #[tokio::test]
    async fn process_v4_pass2_short_has_no_complete() {
        let body = vec![0x35; (64 * 1024) + 17];
        assert_pass2_terminal_failure(body[..body.len() - 1].to_vec(), None).await;
    }

    #[tokio::test]
    async fn process_v4_pass2_long_has_no_complete() {
        let mut body = vec![0x35; (64 * 1024) + 17];
        body.push(1);
        assert_pass2_terminal_failure(body, None).await;
    }

    #[tokio::test]
    async fn process_v4_pass2_nonzero_after_exact_has_no_complete() {
        let body = vec![0x35; (64 * 1024) + 17];
        assert_pass2_terminal_failure(body, Some(2)).await;
    }

    #[tokio::test]
    async fn process_v4_same_size_nondeterminism_fails_pass2_authentication() {
        let body = vec![0x36; (64 * 1024) + 17];
        let mut changed = body.clone();
        changed[64 * 1024] ^= 1;
        let result = run_two_pass_process_serve(&body, &body, &changed, None).await;
        assert_eq!(result.invocations, 2);
        assert_eq!(result.wire.first(), Some(&STATUS_NAR));
        assert!(!result.wire.ends_with(nar_v4::COMPLETE_MARKER));
        assert_eq!(
            result.wire.len(),
            10 + 64 + (64 * 1024),
            "socket contains only header + root proof + authenticated leaf1; changed final leaf never crosses"
        );
        assert_eq!(
            &result.wire[10 + 64..],
            &body[..64 * 1024],
            "the only raw content on the socket is the authenticated prefix"
        );
        assert_process_serve_cleaned(&result);
    }

    #[tokio::test]
    async fn absolute_deadline_reaps_a_backpressured_pass2_and_releases_its_reservation() {
        // Each pass sleeps `pass_delay` before emitting, so pass 2 starts no earlier than
        // `pass_delay` after the serve. A deadline re-armed at pass 2 (or at the blocked write)
        // therefore ends no earlier than `serve_limit + pass_delay`; one absolute deadline ends
        // just after `serve_limit`. The delay is also the slack for the post-deadline reap, and
        // `serve_limit` leaves room for both passes to reach backpressure on a loaded host.
        let pass_delay = Duration::from_millis(500);
        let serve_limit = Duration::from_secs(6);
        let fixture =
            backpressured_process_fixture(serve_limit, &pass_delay.as_secs_f64().to_string());
        let proof_bytes = bao_tree::BaoTree::new(fixture.raw_size as u64, nar_v4::BAO_BLOCK_SIZE)
            .outboard_size() as usize;
        let accepted_before_block = 10 + proof_bytes + (64 * 1024);
        let mock = RequestThenBudgetedWrite::new(&fixture.content, accepted_before_block);
        let blocked = Arc::clone(&mock.write_blocked);
        let written = Arc::clone(&mock.written);
        let started = std::time::Instant::now();
        let serve = tokio::spawn(serve_stream(mock, Arc::clone(&fixture.gate), test_peer()));
        let (pass2_pid, pass2_grandchild) = observe_backpressured_pass2(&fixture, &blocked).await;
        let backpressured_after = started.elapsed();
        assert!(
            backpressured_after < serve_limit,
            "precondition: pass 2 must reach backpressure before the deadline, took {backpressured_after:?}"
        );
        assert_eq!(
            written.lock().unwrap().len(),
            accepted_before_block,
            "header, exact proof, and one authenticated leaf cross before backpressure"
        );
        serve.await.expect("deadline-bounded serve task joins");
        let elapsed = started.elapsed();
        assert!(
            elapsed >= serve_limit,
            "serve returned before its configured absolute deadline: {elapsed:?}"
        );
        assert!(
            elapsed < serve_limit + pass_delay,
            "pass delays plus blocked write must share one {serve_limit:?} absolute deadline: {elapsed:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&fixture.counter).unwrap().trim(),
            "2",
            "deadline reaches pass 2 after exact pass 1"
        );
        wait_for_process_cleanup(
            &fixture.supervisor,
            &fixture.gate,
            &[pass2_pid, pass2_grandchild],
        )
        .await;
    }

    #[tokio::test]
    async fn security_sec85_trailing_byte_reaps_backpressured_producer() {
        let fixture = backpressured_process_fixture(Duration::from_secs(30), "0");
        let proof_bytes = bao_tree::BaoTree::new(fixture.raw_size as u64, nar_v4::BAO_BLOCK_SIZE)
            .outboard_size() as usize;
        let mut mock =
            RequestThenBudgetedWrite::new(&fixture.content, 10 + proof_bytes + (64 * 1024));
        let (tx, rx) = tokio::sync::oneshot::channel();
        mock.tail = Some(rx);
        let blocked = Arc::clone(&mock.write_blocked);
        let serve = tokio::spawn(serve_stream(mock, Arc::clone(&fixture.gate), test_peer()));
        let (pid, child) = observe_backpressured_pass2(&fixture, &blocked).await;
        tx.send(1).unwrap();
        tokio::time::timeout(Duration::from_secs(5), serve)
            .await
            .expect("producer still running after malformed request")
            .unwrap();
        wait_for_process_cleanup(&fixture.supervisor, &fixture.gate, &[pid, child]).await;
    }

    #[tokio::test]
    async fn dropping_a_backpressured_pass2_reaps_descendants_and_releases_reservation() {
        let fixture = backpressured_process_fixture(Duration::from_secs(30), "0");
        let proof_bytes = bao_tree::BaoTree::new(fixture.raw_size as u64, nar_v4::BAO_BLOCK_SIZE)
            .outboard_size() as usize;
        let mock = RequestThenBudgetedWrite::new(&fixture.content, 10 + proof_bytes + (64 * 1024));
        let blocked = Arc::clone(&mock.write_blocked);
        let serve = tokio::spawn(serve_stream(mock, Arc::clone(&fixture.gate), test_peer()));
        let (pass2_pid, pass2_grandchild) = observe_backpressured_pass2(&fixture, &blocked).await;
        serve.abort();
        let _ = serve.await;
        wait_for_process_cleanup(
            &fixture.supervisor,
            &fixture.gate,
            &[pass2_pid, pass2_grandchild],
        )
        .await;
    }

    #[tokio::test]
    async fn dropping_pass1_reaps_descendants_and_releases_reservation() {
        let body = vec![0x71; 4096];
        let content = Blake3Digest::from_raw_nar(&body);
        let pass1_pid = unique_temp("nar4-drop-pass1-pid");
        let pass1_grandchild = unique_temp("nar4-drop-pass1-grandchild");
        let _files = RemoveTestFiles(vec![pass1_pid.clone(), pass1_grandchild.clone()]);
        let pid_arg = pass1_pid.clone();
        let grandchild_arg = pass1_grandchild.clone();
        let probe = OneProbe {
            content,
            declared_size: body.len() as u64,
            make: Box::new(move || ProbedSource::Process {
                program: PathBuf::from("sh"),
                args: vec![
                    OsString::from("-c"),
                    OsString::from(
                        "printf %s $$ > \"$1\"; sleep 1000 & child=$!; \
                         printf %s \"$child\" > \"$2\"; wait",
                    ),
                    OsString::from("nar4-drop-pass1"),
                    pid_arg.clone().into_os_string(),
                    grandchild_arg.clone().into_os_string(),
                ],
            }),
        };
        let supervisor = TaskSupervisor::new();
        let gate = Arc::new(ServeGate::new(
            budget(1 << 20, 1 << 20),
            Arc::new(CatalogNarSupplier::new(probe, "unused-helper")),
            supervisor.handle(),
        ));
        let serve = tokio::spawn(serve_stream(
            RequestThenCapture::new(&content, peer_fabric::ACCEPT_RAW),
            Arc::clone(&gate),
            test_peer(),
        ));
        let (pid, grandchild) = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let pid = std::fs::read_to_string(&pass1_pid)
                    .ok()
                    .and_then(|value| value.trim().parse::<u32>().ok());
                let grandchild = std::fs::read_to_string(&pass1_grandchild)
                    .ok()
                    .and_then(|value| value.trim().parse::<u32>().ok());
                if let (Some(pid), Some(grandchild)) = (pid, grandchild)
                    && supervisor.process_jobs().active_len() != 0
                    && gate.inflight_bytes.load(Ordering::Acquire) == body.len() as u64
                {
                    break (pid, grandchild);
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("pass 1 and its descendant are live under an owned reservation");
        serve.abort();
        let _ = serve.await;
        wait_for_process_cleanup(&supervisor, &gate, &[pid, grandchild]).await;
    }

    #[tokio::test]
    async fn memory_serve_counts_only_authenticated_cleanly_closed_delivery() {
        let announced = vec![0x41; 4096];
        let wrong = Arc::new(vec![0x42; announced.len()]);
        let content = Blake3Digest::from_raw_nar(&announced);
        let wrong_for_probe = Arc::clone(&wrong);
        let probe = OneProbe {
            content,
            declared_size: announced.len() as u64,
            make: Box::new(move || ProbedSource::Memory(Arc::clone(&wrong_for_probe))),
        };
        let wrong_root_gate = Arc::new(ServeGate::new(
            budget(1 << 20, 1 << 30),
            Arc::new(CatalogNarSupplier::new(probe, "unused-helper")),
            TaskSupervisorHandle::disconnected(),
        ));
        let mock = RequestThenCapture::new(&content, peer_fabric::ACCEPT_RAW);
        let wire = Arc::clone(&mock.written);
        serve_stream(mock, Arc::clone(&wrong_root_gate), test_peer()).await;
        assert!(
            wire.lock().unwrap().is_empty(),
            "memory root mismatch must fail before STATUS_NAR"
        );
        assert_eq!(
            wrong_root_gate.counters().admitted,
            0,
            "root-invalid memory supply was not served"
        );
        assert_eq!(
            wrong_root_gate.counters().declined_supply_failed,
            1,
            "root-invalid resident bytes are a supplier failure"
        );

        let honest = vec![0x43; 4096];
        let honest_content = Blake3Digest::from_raw_nar(&honest);
        let write_failure_gate = Arc::new(memory_gate(Arc::new(MemoryNarSupplier::new([honest]))));
        let mock =
            RequestThenCapture::new(&honest_content, peer_fabric::ACCEPT_RAW).with_write_failure();
        serve_stream(mock, Arc::clone(&write_failure_gate), test_peer()).await;
        let counters = write_failure_gate.counters();
        assert_eq!(
            counters.admitted, 0,
            "socket failure before clean close was not a completed serve"
        );
        assert_eq!(
            counters.declined_supply_failed, 0,
            "transport failure must not be mislabeled as supplier failure"
        );
    }

    #[tokio::test]
    async fn memory_supply_must_match_declared_size_before_any_response() {
        let raw = vec![0x44; 4096];
        let content = Blake3Digest::from_raw_nar(&raw);
        for declared_size in [0, (raw.len() as u64) + 1] {
            let mut supplier = MemoryNarSupplier::new([raw.clone()]);
            supplier.set_declared_size(content, declared_size);
            let gate = Arc::new(memory_gate(Arc::new(supplier)));
            let mock = RequestThenCapture::new(&content, peer_fabric::ACCEPT_RAW);
            let wire = Arc::clone(&mock.written);

            serve_stream(mock, Arc::clone(&gate), test_peer()).await;

            assert_eq!(
                wire.lock().unwrap().as_slice(),
                [STATUS_DECLINED, DeclineReason::SupplyFailed.wire()],
                "declared={declared_size}: mismatch may decline but must not emit STATUS_NAR/body"
            );
            let counters = gate.counters();
            assert_eq!(counters.admitted, 0);
            assert_eq!(counters.declined_supply_failed, 1);
            assert_eq!(
                gate.inflight_bytes.load(Ordering::Acquire),
                0,
                "declared={declared_size}: reservation releases after fail-closed mismatch"
            );
        }
    }

    /// AC#5 negotiation END TO END through serve_stream: a Memory server with the DEFAULT
    /// policy (zstd on) actually ships a ZSTD body when the fetcher offers zstd - the captured
    /// wire's codec byte is zstd and its frame decodes to the exact nar (same blob id).
    #[tokio::test]
    async fn serve_stream_negotiates_zstd_when_offered() {
        let raw = b"end-to-end negotiated compression through serve_stream".repeat(400);
        let content = Blake3Digest::from_raw_nar(&raw);
        let supplier = Arc::new(MemoryNarSupplier::new([raw.clone()]));
        let gate = Arc::new(memory_gate(supplier)); // default policy: zstd enabled

        let mock = RequestThenCapture::new(&content, ACCEPT_RAW_AND_ZSTD);
        let wire = Arc::clone(&mock.written);
        tokio::time::timeout(
            Duration::from_secs(5),
            serve_stream(mock, Arc::clone(&gate), test_peer()),
        )
        .await
        .expect("serve completes");

        let wire = wire.lock().unwrap().clone();
        assert_eq!(wire[0], STATUS_NAR, "status byte");
        assert_eq!(
            wire[1],
            WireCodec::Zstd.wire(),
            "server chose zstd when offered"
        );
        // The frame decodes back to the exact nar and the frozen id.
        let mut reader = futures::io::Cursor::new(wire);
        let got = read_response_streamed(
            &mut reader,
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            IDLE,
            &content,
        )
        .await
        .expect("the captured zstd wire decodes");
        assert_eq!(got, raw);
        assert_eq!(Blake3Digest::from_raw_nar(&got), content);
        assert_eq!(gate.counters().admitted, 1);
    }

    /// AC#5 raw fallback (server opt-out): a server whose policy DISABLES zstd serves a RAW
    /// body even though the fetcher offered zstd - the codec byte is raw and the fetch still
    /// succeeds (raw is the mandatory floor, over the SAME protocol).
    #[tokio::test]
    async fn serve_stream_falls_back_to_raw_when_server_disables_zstd() {
        let raw =
            b"a server that opts out of compression serves raw on the same protocol".repeat(50);
        let content = Blake3Digest::from_raw_nar(&raw);
        let supplier = Arc::new(MemoryNarSupplier::new([raw.clone()]));
        let gate = Arc::new(memory_gate(supplier).with_codec_policy(ServeCodecPolicy {
            zstd_enabled: false,
            ..ServeCodecPolicy::default()
        }));

        let mock = RequestThenCapture::new(&content, ACCEPT_RAW_AND_ZSTD);
        let wire = Arc::clone(&mock.written);
        tokio::time::timeout(
            Duration::from_secs(5),
            serve_stream(mock, Arc::clone(&gate), test_peer()),
        )
        .await
        .expect("serve completes");

        let wire = wire.lock().unwrap().clone();
        assert_eq!(
            wire[1],
            WireCodec::Raw.wire(),
            "zstd-disabled server serves raw"
        );
        let mut reader = futures::io::Cursor::new(wire);
        let got = read_response_streamed(
            &mut reader,
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            IDLE,
            &content,
        )
        .await
        .expect("raw fallback decodes");
        assert_eq!(got, raw);
    }

    /// AC#5 raw fallback (client opt-out): a fetcher that offers ONLY raw gets a raw body even
    /// from a zstd-enabled server - mixed codec-capability peers interoperate.
    #[tokio::test]
    async fn serve_stream_serves_raw_when_client_offers_only_raw() {
        let raw =
            b"a fetcher that cannot decode zstd still fetches over the same protocol".repeat(50);
        let content = Blake3Digest::from_raw_nar(&raw);
        let supplier = Arc::new(MemoryNarSupplier::new([raw.clone()]));
        let gate = Arc::new(memory_gate(supplier)); // zstd enabled server

        let mock = RequestThenCapture::new(&content, peer_fabric::ACCEPT_RAW); // raw only
        let wire = Arc::clone(&mock.written);
        tokio::time::timeout(
            Duration::from_secs(5),
            serve_stream(mock, Arc::clone(&gate), test_peer()),
        )
        .await
        .expect("serve completes");

        let wire = wire.lock().unwrap().clone();
        assert_eq!(
            wire[1],
            WireCodec::Raw.wire(),
            "server must honour a raw-only fetcher (mandatory fallback)"
        );
        let mut reader = futures::io::Cursor::new(wire);
        let got = read_response_streamed(
            &mut reader,
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            IDLE,
            &content,
        )
        .await
        .expect("raw fallback decodes");
        assert_eq!(got, raw);
    }

    /// The status arms: NotHeld and Declined map to the right typed fetch failures.
    #[tokio::test]
    async fn read_maps_notheld_and_declined_status_bytes() {
        let content = Blake3Digest::from_bytes([0x22; 32]);

        let mut not_held = futures::io::Cursor::new(vec![STATUS_NOT_HELD]);
        match read_response_streamed(&mut not_held, None, IDLE, &content).await {
            Err(TransferError::NotHeld(got)) => assert_eq!(got, content),
            other => panic!("expected NotHeld, got {other:?}"),
        }

        let mut declined =
            futures::io::Cursor::new(vec![STATUS_DECLINED, DeclineReason::Busy.wire()]);
        match read_response_streamed(&mut declined, None, IDLE, &content).await {
            Err(TransferError::Unavailable(why)) => {
                assert!(why.contains("declined"), "expected a decline, got: {why}")
            }
            other => panic!("expected Unavailable(declined), got {other:?}"),
        }
    }

    /// Drop vs decline — the honest-classification bite: a provider that RESETS or closes the
    /// stream mid-header delivered NO decline frame, so the failure must surface as the
    /// transport condition it is (a DROP) and never render with the decline name or a
    /// serve-budget bound the wire never named. MUTATION: wording either arm as the other
    /// (the old "closed before its status byte" decline-coercion) reddens this.
    #[tokio::test]
    async fn a_mid_header_stream_drop_is_reported_as_a_drop_not_a_decline() {
        let content = Blake3Digest::from_bytes([0x33; 32]);

        // Dropped before ANY status byte (what a non-serving peer's fail-closed accept loop
        // produces: the stream is reset, no frame is written): a drop, never a decline.
        let mut dropped_at_status = futures::io::Cursor::new(Vec::<u8>::new());
        match read_response_streamed(&mut dropped_at_status, None, IDLE, &content).await {
            Err(TransferError::Unavailable(why)) => {
                assert!(
                    why.contains("dropped"),
                    "a mid-header drop must say dropped: {why}"
                );
                assert!(
                    !why.contains("declin"),
                    "a drop must never render as a decline: {why}"
                );
            }
            other => panic!("expected Unavailable(drop), got {other:?}"),
        }

        // Dropped after the status byte, before the codec/size header: still a drop.
        let mut dropped_at_header = futures::io::Cursor::new(vec![STATUS_NAR]);
        match read_response_streamed(&mut dropped_at_header, None, IDLE, &content).await {
            Err(TransferError::Unavailable(why)) => {
                assert!(
                    why.contains("dropped"),
                    "a mid-header drop must say dropped: {why}"
                );
                assert!(
                    !why.contains("declin"),
                    "a drop must never render as a decline: {why}"
                );
            }
            other => panic!("expected Unavailable(drop), got {other:?}"),
        }

        // A REAL decline frame read off the wire still renders as a decline — the two stay
        // distinguishable — and the Busy name asserts no bound the wire did not name (Busy is
        // the coalesced decline for every provider serve budget).
        let mut declined =
            futures::io::Cursor::new(vec![STATUS_DECLINED, DeclineReason::Busy.wire()]);
        match read_response_streamed(&mut declined, None, IDLE, &content).await {
            Err(TransferError::Unavailable(why)) => {
                assert!(
                    why.contains("declined"),
                    "a decline must say declined: {why}"
                );
                assert!(
                    !why.contains("dropped"),
                    "a decline must not say dropped: {why}"
                );
                assert!(
                    !why.contains("in-flight"),
                    "Busy names no specific bound: {why}"
                );
            }
            other => panic!("expected Unavailable(declined), got {other:?}"),
        }
    }

    // -------------------------------------------------------------------------
    // TASK-157 serve-side deadline (the mped-architect finding): a consumer that opens a
    // stream, sends its request, then never READS the response must not park the serve task
    // or pin its in-flight reservation - every serve phase is deadline-bound.
    // -------------------------------------------------------------------------

    /// A stream that delivers a fixed 32-byte request digest on read, then STALLS its read
    /// side (the consumer stays connected but sends nothing more - deliberately NOT EOF, so
    /// the consumer-hung-up reap does not fire), and BLACK-HOLES its write side (the consumer
    /// never reads, so writes never drain). Models the serve-side slowloris.
    struct DigestThenUnreadable {
        digest: [u8; 32],
        accept: u8,
        read_pos: usize,
    }

    impl AsyncRead for DigestThenUnreadable {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            // The request is 33 bytes: 32 digest + the configured accept byte.
            let mut request = [0u8; 33];
            request[..32].copy_from_slice(&self.digest);
            request[32] = self.accept;
            if self.read_pos < request.len() && !buf.is_empty() {
                let start = self.read_pos;
                let n = (request.len() - start).min(buf.len());
                buf[..n].copy_from_slice(&request[start..start + n]);
                self.read_pos += n;
                Poll::Ready(Ok(n))
            } else {
                // Connected but idle: NOT EOF (which would trip `consumer_hung_up`).
                Poll::Pending
            }
        }
    }

    impl AsyncWrite for DigestThenUnreadable {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Pending // the consumer never reads, so a real write would block on backpressure
        }
        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Pending
        }
        fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Pending
        }
    }

    /// FINDING-1 bite: a Process serve whose consumer sends the request then never reads the
    /// response must NOT hang the serve task or pin its in-flight reservation - the serve
    /// deadline caps the write, the reservation is released, and the task terminates. BITE:
    /// drop the `timeout(deadline, write_response(..))` and the write blocks forever, so
    /// `serve_stream` never returns (the 5 s guard trips) and the reservation stays charged.
    #[tokio::test]
    async fn serve_releases_the_reservation_when_the_consumer_never_reads_the_response() {
        let body = b"a NAR whose consumer opens the stream then refuses to read".to_vec();
        let content = Blake3Digest::from_raw_nar(&body);
        let body_str = String::from_utf8(body.clone()).unwrap();
        let probe = OneProbe {
            content,
            declared_size: body.len() as u64,
            make: Box::new(move || ProbedSource::Process {
                program: PathBuf::from("sh"),
                args: vec![
                    OsString::from("-c"),
                    OsString::from(format!("printf %s '{body_str}'")),
                ],
            }),
        };
        let supervisor = TaskSupervisor::new();
        let supplier = Arc::new(CatalogNarSupplier::new(probe, "unused-helper"));
        // A SHORT serve deadline so the bounded write fires fast; the test passes whether
        // production completes first (write then times out) or not (produce times out).
        let short = ServeBudget {
            max_nar_bytes_uncompressed_nar: 1 << 20,
            max_inflight_bytes_uncompressed_nar: 1 << 30,
            max_serve_duration: Duration::from_millis(500),
        };
        let gate = Arc::new(ServeGate::new(short, supplier, supervisor.handle()));

        let mock = DigestThenUnreadable {
            digest: *content.as_bytes(),
            accept: ACCEPT_RAW_AND_ZSTD,
            read_pos: 0,
        };
        let serve = tokio::spawn(serve_stream(mock, Arc::clone(&gate), test_peer()));

        // Must TERMINATE within a small multiple of the deadline (not hang), and the in-flight
        // reservation must be released - proof the non-reading consumer did not pin it.
        tokio::time::timeout(Duration::from_secs(5), serve)
            .await
            .expect("serve_stream must terminate within the serve deadline, not hang forever")
            .expect("serve task joins");
        assert_eq!(
            gate.inflight_bytes.load(Ordering::Acquire),
            0,
            "the in-flight reservation must be released after the bounded serve write"
        );
    }

    /// The body-free process/no-codec decline uses the same absolute deadline as every other
    /// response. Since this mock's write side stays Pending and its read side never reaches EOF,
    /// returning from `serve_stream` logically pins the deadline classification without log capture.
    #[tokio::test]
    async fn process_no_common_codec_decline_write_expires_at_the_absolute_deadline() {
        let body = b"process source whose no-codec decline peer never reads";
        let (supervisor, gate, content) = no_codec_process_gate(body, Duration::from_millis(100));
        let mock = DigestThenUnreadable {
            digest: *content.as_bytes(),
            accept: 0,
            read_pos: 0,
        };

        tokio::time::timeout(
            Duration::from_secs(2),
            serve_stream(mock, Arc::clone(&gate), test_peer()),
        )
        .await
        .expect("no-common-codec decline returns at its absolute response deadline");
        assert_eq!(gate.counters(), ServeCounters::default());
        assert_eq!(gate.inflight_bytes.load(Ordering::Acquire), 0);
        assert_eq!(supervisor.process_jobs().active_len(), 0);
    }

    /// THE DECISIVE ceiling oracle (codex DEEP-gate finding): the in-flight byte ceiling must
    /// bound MEMORY-backed serves too, not only Process ones. A never-reading consumer opens a
    /// Memory serve, which produces inline and then BLOCKS on the write while HOLDING its
    /// reservation; with the ceiling sized for exactly one such NAR, a SECOND serve must be
    /// `Declined(Busy)`. It directly OBSERVES the reservation is NONZERO while the first write
    /// is blocked, then that it releases to zero after the blocked serve is dropped.
    ///
    /// BITE: this is the oracle for the fix. With the pre-fix Memory path (the reservation
    /// dropped inside `admit` BEFORE the write), `inflight` stays 0 while the first consumer
    /// blocks, so (a) the "charged the ceiling" wait times out RED, and (b) the second serve
    /// would be wrongly ADMITTED - the ceiling defeated for memory-backed content.
    #[tokio::test]
    async fn a_never_reading_memory_consumer_holds_the_inflight_ceiling_against_a_second_serve() {
        let nar = vec![0x5au8; 4096];
        let content = Blake3Digest::from_raw_nar(&nar);
        let supplier = Arc::new(MemoryNarSupplier::new([nar.clone()]));
        // The ceiling holds EXACTLY one such NAR, and a LONG serve deadline so the first write
        // stays blocked (the deadline does not race the assertions).
        let tight = ServeBudget {
            max_nar_bytes_uncompressed_nar: 1 << 20,
            max_inflight_bytes_uncompressed_nar: nar.len() as u64,
            max_serve_duration: Duration::from_secs(30),
        };
        let gate = Arc::new(ServeGate::new(
            tight,
            supplier,
            TaskSupervisorHandle::disconnected(),
        ));

        // Never-reader #1: sends the digest, never reads. The Memory serve produces inline then
        // BLOCKS on the write, holding its reservation THROUGH the write (the fix).
        let mock = DigestThenUnreadable {
            digest: *content.as_bytes(),
            accept: ACCEPT_RAW_AND_ZSTD,
            read_pos: 0,
        };
        let serve1 = tokio::spawn(serve_stream(mock, Arc::clone(&gate), test_peer()));

        // OBSERVE the reservation charged while #1 is blocked on its write.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            if gate.inflight_bytes.load(Ordering::Acquire) == nar.len() as u64 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "never-reader #1 never charged the in-flight ceiling - the Memory reservation \
                 was dropped before the blocked write (the ceiling is bypassable)"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // DECISIVE: with #1's reservation held through its blocked write, the ceiling is full,
        // so a second serve is Declined(Busy). Pre-fix, inflight would be 0 here and this would
        // be admitted - the ceiling defeated.
        match gate.admit(&content) {
            Serve::Now {
                response: NarResponse::Declined(DeclineReason::Busy),
                ..
            } => {}
            other => match other {
                Serve::Now { response, .. } => {
                    panic!(
                        "expected the second serve Declined(Busy) while #1 holds the ceiling, got {response:?}"
                    )
                }
                Serve::OffLoop { .. } => panic!("expected Serve::Now for a Memory source"),
            },
        }

        // Drop #1 (abort its blocked write) and confirm the reserve releases back to zero.
        serve1.abort();
        let _ = serve1.await;
        let released = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            if gate.inflight_bytes.load(Ordering::Acquire) == 0 {
                break;
            }
            assert!(
                std::time::Instant::now() < released,
                "the in-flight reserve must release to zero once the blocked serve is dropped"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    // -------------------------------------------------------------------------
    // TASK-203/TASK-197: serve-side streaming zstd, now one frame per authenticated v4 leaf.
    // End-to-end through serve_stream, plus deadline-bound + write-error paths that prove the
    // off-worker pipeline stays preemptible and leak-free.
    // -------------------------------------------------------------------------

    /// A ~512 KiB low-entropy raw NAR: large enough for several 64-KiB Bao leaves and
    /// compressible enough that their independent zstd frames remain small.
    fn multi_leaf_nar(len: usize, seed: u32) -> Vec<u8> {
        let mut raw = Vec::with_capacity(len);
        let mut x = seed;
        while raw.len() < len {
            x = x.wrapping_mul(1103515245).wrapping_add(12345);
            raw.push(((x >> 24) & 0x0f) as u8);
        }
        raw
    }

    /// AC#1 end-to-end: a large multi-leaf nar served through `serve_stream` uses independently
    /// framed zstd leaves that the fetch path decodes to the exact nar and frozen blob id.
    #[tokio::test]
    async fn serve_stream_authenticates_a_large_multi_leaf_nar() {
        let raw = multi_leaf_nar(512 * 1024, 0x0f0f_0f0f);
        let content = Blake3Digest::from_raw_nar(&raw);
        let supplier = Arc::new(MemoryNarSupplier::new([raw.clone()]));
        let gate = Arc::new(memory_gate(supplier));

        let mock = RequestThenCapture::new(&content, ACCEPT_RAW_AND_ZSTD);
        let wire = Arc::clone(&mock.written);
        tokio::time::timeout(
            Duration::from_secs(10),
            serve_stream(mock, Arc::clone(&gate), test_peer()),
        )
        .await
        .expect("serve completes");

        let wire = wire.lock().unwrap().clone();
        assert_eq!(wire[0], STATUS_NAR, "status byte");
        assert_eq!(
            wire[1],
            WireCodec::Zstd.wire(),
            "server selected per-leaf zstd for a large NAR"
        );
        let accounting = nar_v4::NarV4WireAccounting::from_response_protocol_bytes(
            raw.len() as u64,
            WireCodec::Zstd,
            wire.len() as u64,
        )
        .expect("captured response has exact v4 accounting");
        // A real compression happened despite proof/prefix/header/COMPLETE overhead.
        assert!(
            accounting.response_protocol_bytes < raw.len() as u64,
            "the exact v4 response ({} B) must be smaller than the raw NAR ({} B)",
            accounting.response_protocol_bytes,
            raw.len()
        );
        let mut reader = futures::io::Cursor::new(wire);
        let got = read_response_streamed(
            &mut reader,
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            IDLE,
            &content,
        )
        .await
        .expect("the captured streamed zstd wire decodes");
        assert_eq!(got, raw, "the v4 response decodes to the exact NAR");
        assert_eq!(Blake3Digest::from_raw_nar(&got), content, "same blob id");
        assert_eq!(gate.counters().admitted, 1);
    }

    /// AC#1 preemption + no-leak: a large NAR whose consumer NEVER reads must have its streaming
    /// zstd write PREEMPTED by the serve deadline (each owned handoff reaches an await), the serve task
    /// terminate, and the in-flight reservation RELEASE - the streaming path stays deadline-bound
    /// and leak-free. BITE: an un-preemptible whole-nar compress + a never-released reservation
    /// would trip the 5 s guard / leave inflight non-zero.
    #[tokio::test]
    async fn serve_streaming_zstd_stays_deadline_bounded_for_a_non_reading_consumer() {
        let raw = multi_leaf_nar(400 * 1024, 0xbeef_1234);
        let content = Blake3Digest::from_raw_nar(&raw);
        let supplier = Arc::new(MemoryNarSupplier::new([raw.clone()]));
        let short = ServeBudget {
            max_nar_bytes_uncompressed_nar: 1 << 20,
            max_inflight_bytes_uncompressed_nar: 1 << 30,
            max_serve_duration: Duration::from_millis(300),
        };
        let gate = Arc::new(ServeGate::new(
            short,
            supplier,
            TaskSupervisorHandle::disconnected(),
        ));

        let mock = DigestThenUnreadable {
            digest: *content.as_bytes(),
            accept: ACCEPT_RAW_AND_ZSTD,
            read_pos: 0,
        };
        let serve = tokio::spawn(serve_stream(mock, Arc::clone(&gate), test_peer()));
        tokio::time::timeout(Duration::from_secs(5), serve)
            .await
            .expect("serve_stream must terminate within the serve deadline, not hang")
            .expect("serve task joins");
        assert_eq!(
            gate.inflight_bytes.load(Ordering::Acquire),
            0,
            "the reservation must release after the deadline-bounded streamed write"
        );
    }

    // -------------------------------------------------------------------------
    // TASK-62 store-and-forward streaming oracles (AC#1 / AC#3 / AC#7 MECHANISMS),
    // driven through the REAL `open_nar_response_stream` over synthetic /nar/4 wire.
    // Each names its BITE. These are the reader/handoff-level proofs; the end-to-end
    // HTTP-client TTFB (AC#1) and the peer-kill build-survives (AC#3) are the e2e gate,
    // reported separately.
    // -------------------------------------------------------------------------

    /// A `futures::io::Cursor` for the owned-reader (`Send + 'static`) streaming API.
    fn cursor(wire: Vec<u8>) -> futures::io::Cursor<Vec<u8>> {
        futures::io::Cursor::new(wire)
    }

    /// A generous absolute transfer deadline for the clean-transfer oracles - far enough it
    /// never fires. The SHORT-deadline slow-loris bite
    /// (`a_dribbling_peer_is_cut_by_the_absolute_transfer_deadline`) is the one that exercises it.
    fn far_deadline() -> tokio::time::Instant {
        tokio::time::Instant::now() + Duration::from_secs(120)
    }

    /// AC#1 (reader level): the streaming reader delivers the FIRST verified chunk as a
    /// PREFIX SLICE of the NAR, before the whole NAR is collected - the property a `Vec<u8>`
    /// collector at the seam cannot have. Over a multi-leaf NAR the first chunk is strictly
    /// shorter than the whole, and consuming chunk-by-chunk reassembles the exact bytes.
    ///
    /// BITE: revert the seam to buffer-then-`Full` (collect every leaf into one `Vec`): the
    /// consumer then receives ONE chunk equal to the whole NAR - `first.len() == raw.len()` -
    /// and this fails. (The end-to-end TTFB-at-the-client bite lives in the AC#1 HTTP oracle.)
    #[tokio::test]
    async fn streaming_reader_exposes_first_chunk_before_the_whole_nar() {
        // 3 leaves (> 2 so "first < whole" is unambiguous).
        let raw: Vec<u8> = (0..((2 * 64 * 1024) + 123)).map(|i| i as u8).collect();
        let content = Blake3Digest::from_raw_nar(&raw);
        let meter = Arc::new(InflightMeter::new());
        let mut stream = open_nar_response_stream(
            cursor(wire_nar(&raw)),
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            IDLE,
            content,
            ACCEPT_RAW_AND_ZSTD,
            Arc::clone(&meter),
            far_deadline(),
        )
        .await
        .expect("a valid /nar/4 response opens a stream");
        assert_eq!(
            stream.declared_size,
            raw.len() as u64,
            "declared size == signed NarSize (AC#4 Content-Length source)"
        );

        let first = stream
            .next_chunk()
            .await
            .expect("a first chunk")
            .expect("the first chunk is a verified leaf, not an error");
        assert!(
            (first.len() as u64) < raw.len() as u64,
            "the first chunk must be a strict PREFIX slice, not the whole buffered NAR \
             (a seam collector would hand the whole {} B here)",
            raw.len()
        );
        assert_eq!(
            &first[..],
            &raw[..first.len()],
            "the first chunk is the honest NAR prefix"
        );

        let mut got = first.to_vec();
        while let Some(chunk) = stream.next_chunk().await {
            got.extend_from_slice(&chunk.expect("no mid-stream error on a clean transfer"));
        }
        assert_eq!(
            got, raw,
            "chunk-by-chunk delivery reassembles the exact NAR"
        );
    }

    /// AC#7/#2 (mechanism): under a DELIBERATELY SLOW reader the fetch-side in-flight
    /// high-water mark stays within the frozen `MAX_INFLIGHT_FETCH_BYTES_RAM` and is
    /// INDEPENDENT of NAR size; every permit is released (`current() == 0`) at clean EOF.
    ///
    /// BITE: an unbounded / O(NarSize) handoff (an unbounded channel, or forwarding without
    /// the depth-bounded `send` backpressure) drives `hwm` past the bound and makes
    /// `hwm(large) >> hwm(small)` - this asserts the opposite, by integer cross-multiplication.
    /// Wait until the stream's producer can make no more progress without the reader: the
    /// bounded handoff is full and the meter holds a charged leaf beyond the queued ones (the
    /// producer is parked in `send`), or the producer task has finished.
    async fn wait_for_parked_producer(stream: &MeteredNarStream, meter: &Arc<InflightMeter>) {
        let leaf = peer_fabric::STREAM_CHUNK_BYTES as u64;
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let queued = stream.out.len() as u64;
                let parked = stream.out.len() == stream.out.max_capacity()
                    && meter.current() > queued * leaf;
                let finished = stream
                    .driver
                    .as_ref()
                    .is_none_or(|driver| driver.is_finished());
                if parked || finished {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the producer fills the bounded handoff or finishes");
    }

    #[tokio::test]
    async fn inflight_hwm_is_bounded_and_size_independent_under_a_slow_reader() {
        async fn drain_slowly(bytes: usize) -> u64 {
            let raw: Vec<u8> = (0..bytes).map(|i| i as u8).collect();
            let content = Blake3Digest::from_raw_nar(&raw);
            let meter = Arc::new(InflightMeter::new());
            let mut stream = open_nar_response_stream(
                cursor(wire_nar(&raw)),
                Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
                IDLE,
                content,
                ACCEPT_RAW_AND_ZSTD,
                Arc::clone(&meter),
                far_deadline(),
            )
            .await
            .expect("stream opens");
            let mut total: u64 = 0;
            loop {
                // The slowest possible reader: take a leaf only once the producer is parked on
                // the full handoff holding one more charged leaf, or has nothing left to send.
                // A fast reader never fills the channel, so the hwm would be meaningless, and a
                // timed sleep let a CPU-starved Bao verifier thread fall behind the reader.
                wait_for_parked_producer(&stream, &meter).await;
                let Some(chunk) = stream.next_chunk().await else {
                    break;
                };
                let chunk = chunk.expect("clean transfer");
                total += chunk.len() as u64;
            }
            assert_eq!(total, raw.len() as u64, "delivered the whole NAR");
            assert_eq!(
                meter.current(),
                0,
                "AC#7: every in-flight permit is released at clean EOF"
            );
            meter.hwm()
        }

        let hwm_small = drain_slowly(1024 * 1024).await; // 1 MiB, 16 leaves
        let hwm_large = drain_slowly(8 * 1024 * 1024).await; // 8 MiB, 128 leaves
        let bound = peer_fabric::MAX_INFLIGHT_FETCH_BYTES_RAM;
        assert!(
            hwm_small <= bound && hwm_large <= bound,
            "in-flight hwm within the frozen bound {bound}: small={hwm_small} large={hwm_large}"
        );
        // Size INDEPENDENCE (manifest 5/4 rule, integer cross-multiplication):
        // hwm_large / hwm_small <= 5/4  <=>  hwm_large*4 <= hwm_small*5.
        assert!(
            hwm_large * 4 <= hwm_small * 5,
            "in-flight hwm must NOT scale with NAR size: small={hwm_small} large={hwm_large}"
        );
    }

    // -------------------------------------------------------------------------
    // The deferred TEARDOWN oracles: destroying the stream - the one shape a HEAD
    // (the head is committed, the body never polled), a downstream disconnect mid-body and
    // a client cancellation all share - must release EVERY in-flight charge: `current()`
    // back to 0 (not just after a clean drain) AND every meter reference the transfer held
    // dropped (the queued handoff memory is RECLAIMED, not merely uncounted).
    // -------------------------------------------------------------------------

    /// Poll until a torn-down stream has released every charge AND dropped every meter
    /// reference the transfer held: `current()` back to 0 and the test's Arc the only one
    /// left (the stream's and the aborted driver's clones are gone). Bounded so a regression
    /// FAILS with a message instead of hanging the suite.
    async fn wait_for_full_reclamation(meter: &Arc<InflightMeter>) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if meter.current() == 0 && Arc::strong_count(meter) == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("teardown must release every in-flight charge and drop every meter reference");
    }

    /// Teardown oracle: a DROPPED STREAM (the generic hang-up shape) - the consumer drops
    /// the stream while the bounded handoff is full and the producer is parked holding one
    /// more charged leaf. Every charge must be released and the handoff memory reclaimed.
    ///
    /// BITE: revert the release-on-teardown guard (drop the channel without releasing):
    /// the queued leaves stay charged forever and `wait_for_full_reclamation` times out.
    #[tokio::test]
    async fn a_dropped_stream_releases_its_inflight_charge() {
        // More leaves than the depth-3 handoff plus the one parked in `send`, so the
        // producer is parked with bytes charged and queued at the moment of the drop.
        let raw: Vec<u8> = (0..((5 * 64 * 1024) + 123)).map(|i| i as u8).collect();
        let content = Blake3Digest::from_raw_nar(&raw);
        let meter = Arc::new(InflightMeter::new());
        let stream = open_nar_response_stream(
            cursor(wire_nar(&raw)),
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            IDLE,
            content,
            ACCEPT_RAW_AND_ZSTD,
            Arc::clone(&meter),
            far_deadline(),
        )
        .await
        .expect("a valid /nar/4 response opens a stream");
        wait_for_parked_producer(&stream, &meter).await;
        assert!(
            meter.current() > 0,
            "non-vacuous: the handoff holds charged bytes at the drop"
        );
        drop(stream);
        wait_for_full_reclamation(&meter).await;
        assert_eq!(
            meter.current(),
            0,
            "every in-flight permit is released on teardown, not only after a clean drain"
        );
        assert!(
            meter.hwm() <= peer_fabric::MAX_INFLIGHT_FETCH_BYTES_RAM,
            "teardown release must not raise the peak (hwm is monotone and stays bounded)"
        );
    }

    /// Teardown oracle: a HEAD REQUEST - the server commits the head and never polls the
    /// body, so the body (and with it the stream) is dropped WITHOUT a single dequeue. The
    /// producer has charged the bounded handoff; every charge must still be released.
    ///
    /// BITE: sharper than the dropped-stream oracle - NOT ONE chunk was ever dequeued, so
    /// the pre-guard code releases nothing on this path at all and reclamation times out.
    #[tokio::test]
    async fn a_head_request_releases_the_inflight_charge_without_pulling_the_body() {
        let raw: Vec<u8> = (0..((5 * 64 * 1024) + 123)).map(|i| i as u8).collect();
        let content = Blake3Digest::from_raw_nar(&raw);
        let meter = Arc::new(InflightMeter::new());
        let stream = open_nar_response_stream(
            cursor(wire_nar(&raw)),
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            IDLE,
            content,
            ACCEPT_RAW_AND_ZSTD,
            Arc::clone(&meter),
            far_deadline(),
        )
        .await
        .expect("a valid /nar/4 response opens a stream");
        // A HEAD never polls the body: no `next_chunk` call at all. The producer still
        // charges the bounded handoff, so the park proves charges are outstanding.
        wait_for_parked_producer(&stream, &meter).await;
        assert!(
            meter.current() > 0,
            "non-vacuous: the handoff holds charged bytes although no body byte was pulled"
        );
        drop(stream);
        wait_for_full_reclamation(&meter).await;
        assert_eq!(
            meter.current(),
            0,
            "a HEAD must release every in-flight permit although no body byte was pulled"
        );
    }

    /// Teardown oracle: a DOWNSTREAM DISCONNECT MID-BODY - the consumer has been pulling
    /// verified leaves (the body is mid-stream) and then hangs up with the handoff charged.
    ///
    /// BITE: the pre-guard code releases only at dequeue; the leaves still queued at the
    /// disconnect stay charged forever and reclamation times out.
    #[tokio::test]
    async fn a_downstream_disconnect_mid_body_releases_the_inflight_charge() {
        let raw: Vec<u8> = (0..((5 * 64 * 1024) + 123)).map(|i| i as u8).collect();
        let content = Blake3Digest::from_raw_nar(&raw);
        let meter = Arc::new(InflightMeter::new());
        let mut stream = open_nar_response_stream(
            cursor(wire_nar(&raw)),
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            IDLE,
            content,
            ACCEPT_RAW_AND_ZSTD,
            Arc::clone(&meter),
            far_deadline(),
        )
        .await
        .expect("a valid /nar/4 response opens a stream");
        // Mid-body: some honest leaves delivered (and released at dequeue) ...
        let first = stream
            .next_chunk()
            .await
            .expect("a first chunk")
            .expect("a verified leaf, not an error");
        let second = stream
            .next_chunk()
            .await
            .expect("a second chunk")
            .expect("a verified leaf, not an error");
        assert!(!first.is_empty() && !second.is_empty());
        // ... then the consumer disconnects while the handoff is charged again.
        wait_for_parked_producer(&stream, &meter).await;
        assert!(
            meter.current() > 0,
            "non-vacuous: the handoff holds charged bytes at the disconnect"
        );
        drop(stream);
        wait_for_full_reclamation(&meter).await;
        assert_eq!(
            meter.current(),
            0,
            "a mid-body disconnect must release every still-charged permit"
        );
    }

    /// A reader that yields `data` then fails with a transport error - a peer whose
    /// connection aborted mid-body (a reset, not a clean EOF).
    struct AbortingReader {
        data: Vec<u8>,
        pos: usize,
    }

    impl futures::io::AsyncRead for AbortingReader {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &mut [u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            if self.pos < self.data.len() {
                let n = (self.data.len() - self.pos).min(buf.len());
                let start = self.pos;
                buf[..n].copy_from_slice(&self.data[start..start + n]);
                self.pos += n;
                std::task::Poll::Ready(Ok(n))
            } else {
                // The connection RESET mid-body: an error, never a clean EOF (which is the
                // truncation shape the terminal-contract oracle already covers).
                std::task::Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "peer aborted mid-body",
                )))
            }
        }
    }

    /// Teardown oracle: a PEER ABORT MID-BODY - the provider's connection dies with leaves
    /// charged and queued, and the consumer then hangs up (the daemon-side driver drops the
    /// stream when its own body is gone). The aborted transfer must not pin charges: the
    /// handoff memory reclaimed and `current()` back to 0.
    ///
    /// BITE: the pre-guard code releases only at dequeue and on the send-error branch; the
    /// leaves queued when the wire died stay charged and reclamation times out.
    #[tokio::test]
    async fn a_peer_abort_mid_body_releases_the_inflight_charge() {
        let raw: Vec<u8> = (0..((5 * 64 * 1024) + 123)).map(|i| i as u8).collect();
        let content = Blake3Digest::from_raw_nar(&raw);
        let full = wire_nar(&raw);
        // A valid header plus ~55% of the body, then the connection aborts: several leaves
        // authenticate and queue, the terminal contract then fails (transport error).
        let aborted = full[..(full.len() * 55 / 100)].to_vec();
        let meter = Arc::new(InflightMeter::new());
        let mut stream = open_nar_response_stream(
            AbortingReader {
                data: aborted,
                pos: 0,
            },
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            IDLE,
            content,
            ACCEPT_RAW_AND_ZSTD,
            Arc::clone(&meter),
            far_deadline(),
        )
        .await
        .expect("the header is intact, so the stream opens; the body then aborts");
        // Mid-body: at least one honest verified leaf pulled before the hang-up.
        let first = stream
            .next_chunk()
            .await
            .expect("an honest prefix leaf")
            .expect("a verified leaf, not an error");
        assert!(!first.is_empty());
        // Let the aborted transfer settle (leaves queued / driver finished) before the
        // hang-up, so the outstanding-charge claim is not a scheduler race.
        wait_for_parked_producer(&stream, &meter).await;
        assert!(
            meter.current() > 0,
            "non-vacuous: leaves are still charged when the consumer hangs up on the abort"
        );
        drop(stream);
        wait_for_full_reclamation(&meter).await;
        assert_eq!(
            meter.current(),
            0,
            "a peer abort must not pin in-flight charges past the teardown"
        );
    }

    /// AC#3 (mechanism): a TRUNCATED mid-body transfer surfaces as a TERMINAL `Err` chunk
    /// AFTER the honest verified prefix - NEVER a clean `None` that would present a partial
    /// NAR as complete, and never a wrong byte. This is the reader-level shape of the PRD
    /// additive invariant: once bytes are committed to the client, a mid-body peer failure is
    /// visible, so Nix refetches; the daemon never launders truncation into apparent success.
    ///
    /// BITE: drop the `verified.finish()` terminal check (close the channel cleanly on EOF
    /// regardless of the verifier result): the consumer then sees `None` after a partial NAR -
    /// silent truncation - and `saw_terminal_error` is false.
    #[tokio::test]
    async fn a_truncated_transfer_ends_in_a_terminal_error_never_a_clean_partial() {
        let raw: Vec<u8> = (0..(8 * 64 * 1024)).map(|i| i as u8).collect(); // 8 leaves
        let content = Blake3Digest::from_raw_nar(&raw);
        let full = wire_nar(&raw);
        // Cut the transfer at ~55%: several leaves authenticate + deliver, COMPLETE never
        // arrives, transport EOF is seen WITHOUT the completion marker.
        let truncated = full[..(full.len() * 55 / 100)].to_vec();
        let meter = Arc::new(InflightMeter::new());
        let mut stream = open_nar_response_stream(
            cursor(truncated),
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            IDLE,
            content,
            ACCEPT_RAW_AND_ZSTD,
            Arc::clone(&meter),
            far_deadline(),
        )
        .await
        .expect("the header is intact, so the stream opens; the body is where it dies");

        let mut got: Vec<u8> = Vec::new();
        let mut saw_terminal_error = false;
        while let Some(chunk) = stream.next_chunk().await {
            match chunk {
                Ok(bytes) => got.extend_from_slice(&bytes),
                Err(_) => {
                    saw_terminal_error = true;
                    break;
                }
            }
        }
        assert!(
            saw_terminal_error,
            "a truncated transfer MUST end in a terminal error, not a clean partial EOF \
             (silent truncation would let Nix accept a short NAR)"
        );
        assert_eq!(
            got,
            raw[..got.len()],
            "every delivered chunk is the HONEST prefix - a mid-body failure never yields wrong bytes"
        );
    }

    /// AC#3 (mechanism, strongest "never wrong bytes"): a holder serving bytes that do NOT
    /// authenticate against the requested BLAKE3 (gate 1) yields ZERO honest `Ok` chunks and a
    /// terminal `Err` - Bao rejects at the root before any wrong byte is exposed.
    ///
    /// BITE: expose leaves before Bao authenticates them (drop the per-leaf gate): a wrong
    /// `Ok` chunk would appear and `wrong_ok_chunks` would be non-zero.
    #[tokio::test]
    async fn wrong_content_never_yields_an_ok_chunk_only_a_terminal_error() {
        let served: Vec<u8> = (0..(3 * 64 * 1024)).map(|i| i as u8).collect();
        let requested_other: Vec<u8> = (0..(3 * 64 * 1024)).map(|i| (i as u8) ^ 0xff).collect();
        let requested = Blake3Digest::from_raw_nar(&requested_other);
        // The wire carries `served`'s honest bao tree, but we ASK for a different digest.
        let meter = Arc::new(InflightMeter::new());
        let mut stream = open_nar_response_stream(
            cursor(wire_nar(&served)),
            Some(SignedNarSize::from_verified_narinfo(served.len() as u64)),
            IDLE,
            requested,
            ACCEPT_RAW_AND_ZSTD,
            Arc::clone(&meter),
            far_deadline(),
        )
        .await
        .expect("header (status/size) is well-formed; the digest mismatch dies in the body");

        let mut wrong_ok_chunks = 0usize;
        let mut saw_terminal_error = false;
        while let Some(chunk) = stream.next_chunk().await {
            match chunk {
                Ok(_) => wrong_ok_chunks += 1,
                Err(_) => {
                    saw_terminal_error = true;
                    break;
                }
            }
        }
        assert_eq!(
            wrong_ok_chunks, 0,
            "gate 1 (Bao) must reject wrong content at the root - NO Ok chunk may carry \
             bytes that do not authenticate to the requested digest"
        );
        assert!(
            saw_terminal_error,
            "wrong content must surface as a terminal error, so the fetch fails closed"
        );
    }

    /// A reader that delivers `data` then STALLS (`Poll::Pending`, no waker) forever - a peer
    /// that sent a valid header + prefix and then went silent WITHOUT closing the connection.
    struct StallingReader {
        data: Vec<u8>,
        pos: usize,
    }

    impl futures::io::AsyncRead for StallingReader {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &mut [u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            if self.pos < self.data.len() {
                let n = (self.data.len() - self.pos).min(buf.len());
                let start = self.pos;
                buf[..n].copy_from_slice(&self.data[start..start + n]);
                self.pos += n;
                std::task::Poll::Ready(Ok(n))
            } else {
                // Silent stall: never EOF (Ready(0)), never error - only the ABSOLUTE deadline
                // (or, absent it, body_idle_timeout) can end this.
                std::task::Poll::Pending
            }
        }
    }

    /// HIGH-1 (absolute transfer deadline): the streamed body is bounded by an ABSOLUTE deadline,
    /// not just the RENEWABLE `body_idle_timeout`. A peer that sends a valid header + prefix then
    /// STALLS (never EOFs) is cut by the deadline, surfacing a TERMINAL `Err` (so the HTTP body
    /// errors and Nix refetches) - it does NOT hold the committed response open indefinitely.
    ///
    /// BITE: revert HIGH-1 (drop the `timeout_at(transfer_deadline, ..)` around the producer) and
    /// the pump blocks on the stalled read until `body_idle_timeout` - so the terminal error would
    /// arrive only after ~`body_idle_timeout`. This asserts it arrives well WITHIN a
    /// body_idle_timeout that is set FAR longer than the deadline, which holds ONLY when the
    /// absolute deadline is enforced.
    #[tokio::test]
    async fn a_stalled_peer_is_cut_by_the_absolute_transfer_deadline_not_the_idle_timeout() {
        let raw: Vec<u8> = (0..(8 * 64 * 1024)).map(|i| i as u8).collect(); // 8 leaves
        let content = Blake3Digest::from_raw_nar(&raw);
        let full = wire_nar(&raw);
        // A valid header + ~40% of the body, then the peer stalls (Pending forever).
        let prefix = full[..(full.len() * 40 / 100)].to_vec();
        // body_idle_timeout is set FAR longer than the deadline, so if the terminal error arrives
        // within the deadline it CANNOT be the idle timeout that produced it.
        let long_idle = Duration::from_secs(30);
        let short_deadline = Duration::from_millis(400);
        let meter = Arc::new(InflightMeter::new());
        let mut stream = open_nar_response_stream(
            StallingReader {
                data: prefix,
                pos: 0,
            },
            Some(SignedNarSize::from_verified_narinfo(raw.len() as u64)),
            long_idle,
            content,
            ACCEPT_RAW_AND_ZSTD,
            Arc::clone(&meter),
            tokio::time::Instant::now() + short_deadline,
        )
        .await
        .expect("the header is intact, so the stream opens; the body then stalls");

        let started = std::time::Instant::now();
        let outcome = loop {
            match stream.next_chunk().await {
                Some(Ok(_)) => continue, // honest verified prefix leaves
                Some(Err(error)) => break Some(error),
                None => break None, // clean EOF == silent partial (the failure mode)
            }
        };
        let elapsed = started.elapsed();
        assert!(
            outcome
                .as_ref()
                .is_some_and(|e| e.kind() == io::ErrorKind::TimedOut),
            "a stalled body must surface a TERMINAL TimedOut error, never a clean EOF (silent \
             partial): got {outcome:?}"
        );
        assert!(
            elapsed < long_idle,
            "the ABSOLUTE deadline (not body_idle_timeout={long_idle:?}) must cut the stalled \
             transfer - reverting HIGH-1 makes this ~{long_idle:?}: elapsed={elapsed:?}"
        );
    }
}

// TASK-296 AC#2: async /nar/4 request/response framing fuzz targets (BROAD tier).
#[cfg(test)]
#[path = "nar_framing_fuzz.rs"]
mod framing_fuzz;

#[cfg(kani)]
mod receiver_proofs {
    use super::*;

    #[kani::proof]
    fn proof_unknown_decline_never_reports_busy() {
        let byte: u8 = kani::any();
        let reason = DeclineReason::from_wire(byte);
        assert_eq!(reason.wire(), if byte <= 3 { byte } else { 2 });
    }

    /// Check the real parser with every known, offered codec. Consider both
    /// signed and unsigned responses, including sizes above the unsigned cap.
    #[kani::proof]
    #[kani::unwind(1)]
    fn proof_offered_header_respects_signed_or_default_cap() {
        let code: u8 = kani::any();
        kani::assume(code <= 2);
        let mask: u8 = kani::any();
        kani::assume(mask & (1u8 << code) != 0);
        let size: u64 = kani::any();
        let signed: bool = kani::any();
        let over: bool = kani::any();
        let expected = signed.then_some(SignedNarSize::from_verified_narinfo(size));
        let limit = if signed { size } else { MAX_NAR_RESPONSE_BYTES };
        let raw_size = if over {
            limit.saturating_add(1)
        } else if signed {
            size
        } else {
            size.min(limit)
        };
        let mut header = [0; 9];
        header[0] = code;
        header[1..].copy_from_slice(&raw_size.to_le_bytes());
        let content = Blake3Digest::from_bytes([0; 32]);
        let result = parse_nar_status_header(header, expected, &content, mask);
        match result {
            Ok(valid) => {
                assert!(raw_size <= limit);
                assert_eq!(valid.codec.wire(), code);
                assert_eq!(valid.raw_size, raw_size);
            }
            Err(TransferError::TooLarge {
                limit: cap,
                streamed,
            }) => {
                assert!(raw_size > limit);
                assert_eq!(cap, limit);
                assert_eq!(streamed, raw_size);
            }
            Err(_) => panic!("unexpected rejection of offered codec"),
        }
    }

    /// Two arbitrarily split reads of a four-byte symbolic payload. Capturing
    /// a bounded prefix must neither swallow the overrun nor duplicate bytes.
    #[kani::proof]
    #[kani::unwind(6)]
    fn proof_inline_capture_preserves_stream_and_caps_prefix() {
        use std::io::Read;
        let payload: [u8; 4] = kani::any();
        let split: usize = kani::any();
        let limit: usize = kani::any();
        kani::assume(split <= 4);
        kani::assume(limit <= 5);
        let mut reader = BoundedCaptureReader::new(&payload[..], limit);
        let mut output = [0; 4];
        assert_eq!(reader.read(&mut output[..split]).unwrap(), split);
        assert_eq!(reader.captured.len(), limit.min(split));
        assert_eq!(reader.read(&mut output[split..]).unwrap(), 4 - split);
        assert_eq!(reader.read(&mut [0]).unwrap(), 0);
        assert_eq!(output, payload);
        let prefix = reader.into_captured();
        assert_eq!(prefix.len(), limit.min(4));
        for i in 0..prefix.len() {
            assert_eq!(prefix[i], payload[i]);
        }
    }
}
