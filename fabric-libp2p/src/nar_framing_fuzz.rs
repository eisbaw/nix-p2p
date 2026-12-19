//! BROAD-cadence structured fuzz targets for the `/nar/4` ASYNC request/response
//! FRAMING loops (TASK-296 AC#2). `fuzz_nar_v4_decode_verified` (src/fuzz.rs)
//! covers only the synchronous Bao body verifier; these drive the real tokio
//! loops end to end over a scripted in-memory socket:
//!
//! * `fuzz_nar_response_framing` - the FETCH side, `read_response_streamed_since`:
//!   status byte, codec/size header, Bao body, COMPLETE marker and FIN, delivered
//!   in arbitrary chunk sizes, under mutation (flipped bytes, truncation, a lying
//!   raw-size prefix, a rewritten status/codec byte, trailing garbage) and an
//!   optional mid-stream STALL (the peer stops sending without FIN).
//! * `fuzz_nar_serve_request_framing` - the SERVE side, `serve_stream`: an
//!   arbitrary (possibly short, possibly stalled) 33-byte request.
//!
//! # Invariants (beyond "does not panic")
//!
//! Fetch side:
//!  1. TERMINATION: every case returns within a harness bound - a malformed length
//!     prefix or a stall can never park the loop (the per-read idle timeout fires).
//!  2. INTEGRITY: `Ok` only with EXACTLY the source bytes (never a short, padded
//!     or substituted NAR).
//!  3. NON-VACUITY / CHUNKING INDEPENDENCE: an unmutated, unstalled response the
//!     request accepts decodes to the source under EVERY chunk schedule.
//!  4. A stall anywhere (even after the last byte, i.e. no FIN) is an `Err`.
//!
//! Serve side:
//!  1. TERMINATION within the serve deadline (+ slack), even for a stalled request.
//!  2. A short request (< 33 bytes before EOF/stall) gets NO response bytes.
//!  3. A complete request gets exactly one well-formed response: an unknown digest
//!     is `NOT_HELD`; a held digest whose accept mask offers a servable codec is a
//!     NAR in a codec the mask offered that the fetch side decodes to the source;
//!     a mask offering nothing servable is `DECLINED`.
//!
//! See `fuzz/README.md` for cadence (`just fuzz-smoke`) and the triage runbook.

#![cfg(test)]

use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use futures::{AsyncRead, AsyncWrite};
use peer_fabric::{ACCEPT_RAW, ACCEPT_RAW_AND_ZSTD, ACCEPT_ZSTD, Blake3Digest, WireCodec};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};

use super::*;

/// The wall-clock bounds one case runs under.
#[derive(Clone, Copy, Debug)]
struct Timing {
    /// Per-read idle bound for the fetch loop: a stall case costs about this much.
    idle: Duration,
    /// Absolute harness bound per case: a case exceeding it is a HANG (a bug).
    hang: Duration,
    /// The serve deadline (the gate's `max_serve_duration`).
    serve_deadline: Duration,
}

/// Every case runs under TIGHT bounds first: small, so stall cases stay cheap and
/// shrinking a hang stays affordable, but far above an in-memory exchange (the
/// largest legitimate case is a ~64 KiB multi-leaf debug-build decode).
const TIGHT: Timing = Timing {
    idle: Duration::from_millis(40),
    hang: Duration::from_secs(2),
    serve_deadline: Duration::from_millis(300),
};

/// A case that fails under TIGHT is re-checked under RELAXED before it counts. A
/// loaded CI runner (many jobs fanned out on one host) can delay a correct case
/// past a 40 ms idle bound, but not past these; a real hang still exceeds
/// `RELAXED.hang`, and an invariant violation repeats under any timing.
const RELAXED: Timing = Timing {
    idle: Duration::from_secs(2),
    hang: Duration::from_secs(30),
    serve_deadline: Duration::from_secs(5),
};

/// Run `check` under TIGHT, and only if that fails, again under RELAXED: the case
/// fails only when it fails under both.
fn under_both_timings(check: impl Fn(Timing) -> Result<(), String>) -> Result<(), String> {
    check(TIGHT).or_else(|tight| {
        check(RELAXED).map_err(|relaxed| format!("{relaxed} (and under tight timing: {tight})"))
    })
}

/// Fixed seed by default, FREE seed under `PROPTEST_FREE_SEED` (see
/// `crate::fuzz::fuzz_runner` / daemon-core `prop_support` for the rationale).
fn fuzz_runner(default_cases: u32) -> TestRunner {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|raw| raw.parse::<u32>().ok())
        .unwrap_or(default_cases);
    let config = Config {
        cases,
        // Bound minimisation: shrinking a HANG re-runs a HANG-long case per step.
        max_shrink_time: 60_000,
        ..Config::default()
    };
    if std::env::var_os("PROPTEST_FREE_SEED").is_some() {
        TestRunner::new(config)
    } else {
        TestRunner::new_with_rng(config, TestRng::deterministic_rng(RngAlgorithm::ChaCha))
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime")
}

/// A socket read half that replays `data` in `schedule`-sized pieces (cycled; a
/// `0` entry is clamped to 1 - a real read of 0 is EOF), then either EOFs or,
/// when `stall_at` is reached, returns `Pending` forever WITHOUT FIN (a peer that
/// stops sending but keeps the stream open).
struct ScriptedReader {
    data: Vec<u8>,
    pos: usize,
    schedule: Vec<usize>,
    step: usize,
    stall_at: Option<usize>,
}

impl ScriptedReader {
    fn new(data: Vec<u8>, schedule: Vec<usize>, stall_at: Option<usize>) -> Self {
        ScriptedReader {
            data,
            pos: 0,
            schedule,
            step: 0,
            stall_at,
        }
    }
}

impl AsyncRead for ScriptedReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        if let Some(stall) = self.stall_at
            && self.pos >= stall
        {
            return Poll::Pending; // never woken: only a timeout gets the caller out
        }
        let limit = self.stall_at.unwrap_or(usize::MAX).min(self.data.len());
        if self.pos >= limit || buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let want = self.schedule[self.step % self.schedule.len()].max(1);
        self.step += 1;
        let n = want.min(buf.len()).min(limit - self.pos);
        let start = self.pos;
        buf[..n].copy_from_slice(&self.data[start..start + n]);
        self.pos += n;
        Poll::Ready(Ok(n))
    }
}

/// Frame a complete `/nar/4` response exactly as the production serve path does.
fn wire_response(raw: &[u8], codec: WireCodec) -> Vec<u8> {
    let mut cursor = io::Cursor::new(raw);
    let outboard = nar_v4::create_outboard(&mut cursor, raw.len() as u64).expect("outboard");
    let mut wire = vec![STATUS_NAR, codec.wire()];
    wire.extend_from_slice(&(raw.len() as u64).to_le_bytes());
    nar_v4::encode_validated(raw, &outboard, &mut wire, codec, 3).expect("encode");
    wire.extend_from_slice(nar_v4::COMPLETE_MARKER);
    wire
}

/// How a well-formed response is corrupted before delivery.
#[derive(Debug, Clone)]
enum Mutation {
    None,
    /// XOR one byte (anywhere: status, codec, size prefix, proof, leaf, marker).
    Flip {
        at: prop::sample::Index,
        xor: u8,
    },
    /// Cut the stream at a strict prefix (then a clean FIN).
    Truncate {
        at: prop::sample::Index,
    },
    /// Rewrite the 8-byte little-endian raw-size prefix (a lying length header).
    Size(u64),
    /// Rewrite the status byte.
    Status(u8),
    /// Rewrite the codec byte.
    Codec(u8),
    /// Append bytes after the COMPLETE marker.
    Trailing(Vec<u8>),
}

impl Mutation {
    fn apply(&self, wire: &mut Vec<u8>) {
        match self {
            Mutation::None => {}
            Mutation::Flip { at, xor } => {
                let i = at.index(wire.len());
                wire[i] ^= *xor;
            }
            Mutation::Truncate { at } => {
                let cut = at.index(wire.len());
                wire.truncate(cut);
            }
            Mutation::Size(size) => wire[2..10].copy_from_slice(&size.to_le_bytes()),
            Mutation::Status(byte) => wire[0] = *byte,
            Mutation::Codec(byte) => wire[1] = *byte,
            Mutation::Trailing(extra) => wire.extend_from_slice(extra),
        }
    }
}

fn mutation() -> impl Strategy<Value = Mutation> {
    prop_oneof![
        3 => Just(Mutation::None),
        3 => (any::<prop::sample::Index>(), 1u8..=255).prop_map(|(at, xor)| Mutation::Flip { at, xor }),
        2 => any::<prop::sample::Index>().prop_map(|at| Mutation::Truncate { at }),
        1 => prop_oneof![
            any::<u64>(),
            0u64..70_000,
            Just(u64::MAX),
            Just(MAX_NAR_RESPONSE_BYTES),
            Just(MAX_NAR_RESPONSE_BYTES + 1),
        ]
        .prop_map(Mutation::Size),
        1 => any::<u8>().prop_map(Mutation::Status),
        1 => any::<u8>().prop_map(Mutation::Codec),
        1 => prop::collection::vec(any::<u8>(), 1..64).prop_map(Mutation::Trailing),
    ]
}

/// NAR-sized content: mostly sub-leaf, sometimes crossing the 64 KiB Bao leaf so
/// the multi-leaf proof path and leaf-boundary framing are exercised.
fn raw_content() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        6 => prop::collection::vec(any::<u8>(), 1..4096),
        1 => (prop::collection::vec(any::<u8>(), 1..32), 64usize * 1024 - 2..64 * 1024 + 300)
            .prop_map(|(pattern, len)| pattern.iter().copied().cycle().take(len).collect()),
    ]
}

/// What the fetcher believes about the size: the signed NarSize, none (cold
/// start), or a wrong value.
#[derive(Debug, Clone)]
enum Expected {
    Signed,
    Unknown,
    Wrong(u64),
}

#[derive(Clone)]
struct FetchCase {
    raw: Vec<u8>,
    zstd: bool,
    accept: u8,
    expected: Expected,
    mutation: Mutation,
    schedule: Vec<usize>,
    /// `Some(fraction)`: stall after `fraction` of the (mutated) wire.
    stall: Option<prop::sample::Index>,
}

/// Compact Debug: a failing case prints the NAR's length and BLAKE3 (plus a short
/// prefix), not tens of KiB of bytes; the rest of the case prints verbatim.
impl std::fmt::Debug for FetchCase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FetchCase")
            .field("raw_len", &self.raw.len())
            .field(
                "raw_blake3",
                &Blake3Digest::from_raw_nar(&self.raw).to_string(),
            )
            .field("raw_prefix", &&self.raw[..self.raw.len().min(16)])
            .field("zstd", &self.zstd)
            .field("accept", &format_args!("{:#04x}", self.accept))
            .field("expected", &self.expected)
            .field("mutation", &self.mutation)
            .field("schedule", &self.schedule)
            .field("stall", &self.stall)
            .finish()
    }
}

fn fetch_case() -> impl Strategy<Value = FetchCase> {
    (
        raw_content(),
        any::<bool>(),
        prop_oneof![
            4 => Just(ACCEPT_RAW_AND_ZSTD),
            1 => Just(ACCEPT_RAW),
            1 => Just(ACCEPT_ZSTD),
            1 => any::<u8>(),
        ],
        prop_oneof![
            4 => Just(Expected::Signed),
            2 => Just(Expected::Unknown),
            1 => any::<u64>().prop_map(Expected::Wrong),
        ],
        mutation(),
        prop::collection::vec(0usize..9000, 1..6),
        prop_oneof![7 => Just(None), 1 => any::<prop::sample::Index>().prop_map(Some)],
    )
        .prop_map(
            |(raw, zstd, accept, expected, mutation, schedule, stall)| FetchCase {
                raw,
                zstd,
                accept,
                expected,
                mutation,
                schedule,
                stall,
            },
        )
}

fn check_fetch(
    rt: &tokio::runtime::Runtime,
    case: &FetchCase,
    timing: Timing,
) -> Result<(), String> {
    let codec = if case.zstd {
        WireCodec::Zstd
    } else {
        WireCodec::Raw
    };
    let content = Blake3Digest::from_raw_nar(&case.raw);
    let mut wire = wire_response(&case.raw, codec);
    let pristine = wire.clone();
    case.mutation.apply(&mut wire);
    let stall_at = case.stall.as_ref().map(|at| at.index(wire.len() + 1));
    let expected_size = match case.expected {
        Expected::Signed => Some(peer_fabric::SignedNarSize::from_verified_narinfo(
            case.raw.len() as u64,
        )),
        Expected::Unknown => None,
        Expected::Wrong(size) => Some(peer_fabric::SignedNarSize::from_verified_narinfo(size)),
    };
    let mut reader = ScriptedReader::new(wire.clone(), case.schedule.clone(), stall_at);

    let outcome = rt.block_on(async {
        tokio::time::timeout(
            timing.hang,
            read_response_streamed_since(
                &mut reader,
                expected_size,
                timing.idle,
                &content,
                std::time::Instant::now(),
                case.accept,
            ),
        )
        .await
    });
    let result = match outcome {
        Ok(result) => result,
        Err(_) => return Err(format!("fetch framing loop HUNG past {:?}", timing.hang)),
    };

    // INTEGRITY: Ok only with exactly the source.
    if let Ok(nar) = &result {
        if nar.bytes != case.raw {
            return Err(format!(
                "Ok with WRONG bytes ({} vs {} source bytes) under {:?}",
                nar.bytes.len(),
                case.raw.len(),
                case.mutation
            ));
        }
        if nar.selected_codec != codec {
            return Err("Ok reported a codec other than the one on the wire".into());
        }
        // The negotiated-carrier contract: a codec the request never offered fails.
        let bit = if case.zstd { ACCEPT_ZSTD } else { ACCEPT_RAW };
        if case.accept & bit == 0 {
            return Err(format!(
                "Ok over codec {codec:?} that accept {:#04x} never offered",
                case.accept
            ));
        }
        // A declared size that disagrees with the signed NarSize fails.
        if let Some(signed) = expected_size
            && signed.get() != case.raw.len() as u64
        {
            return Err(format!(
                "Ok although signed NarSize {signed} != {}",
                case.raw.len()
            ));
        }
    }

    // A stall (no FIN) can never be a success.
    if stall_at.is_some() && result.is_ok() {
        return Err(format!("stalled stream (at {stall_at:?}) returned Ok"));
    }

    // NON-VACUITY: a pristine, unstalled, acceptable response always succeeds.
    let codec_bit = if case.zstd { ACCEPT_ZSTD } else { ACCEPT_RAW };
    let size_ok = !matches!(case.expected, Expected::Wrong(w) if w != case.raw.len() as u64);
    if wire == pristine
        && stall_at.is_none()
        && case.accept & codec_bit != 0
        && size_ok
        && let Err(error) = &result
    {
        return Err(format!(
            "a well-formed acceptable response was REJECTED under schedule {:?}: {error}",
            case.schedule
        ));
    }
    Ok(())
}

#[test]
#[ignore = "BROAD fuzz tier (TASK-296 AC#2) - run via `just fuzz-smoke`, never the fast loop"]
fn fuzz_nar_response_framing() {
    let rt = runtime();
    // Fixed boundary seeds first (cheap, deterministic, multi-leaf both codecs).
    for size in [1usize, 64 * 1024 - 1, 64 * 1024, 64 * 1024 + 1] {
        let raw: Vec<u8> = (0..size).map(|i| (i as u8).wrapping_mul(13)).collect();
        for zstd in [false, true] {
            for schedule in [vec![1], vec![7, 4096], vec![1 << 20]] {
                let case = FetchCase {
                    raw: raw.clone(),
                    zstd,
                    accept: ACCEPT_RAW_AND_ZSTD,
                    expected: Expected::Signed,
                    mutation: Mutation::None,
                    schedule,
                    stall: None,
                };
                under_both_timings(|timing| check_fetch(&rt, &case, timing))
                    .unwrap_or_else(|msg| panic!("seed size {size}: {msg}"));
            }
        }
    }
    fuzz_runner(256)
        .run(&fetch_case(), |case| {
            under_both_timings(|timing| check_fetch(&rt, &case, timing))
                .map_err(TestCaseError::fail)
        })
        .unwrap();
}

// ------------------------------------------------------------ serve side ----

/// A full-duplex socket for `serve_stream`: reads replay the request script, then
/// either EOF (requester half-closed) or idle `Pending` (connected, still
/// interested - what a real requester does while it reads the response);
/// writes are captured.
struct ScriptedDuplex {
    reader: ScriptedReader,
    idle_after_request: bool,
    written: Arc<Mutex<Vec<u8>>>,
}

impl AsyncRead for ScriptedDuplex {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        let delivered_all = this.reader.pos >= this.reader.data.len();
        if delivered_all && this.idle_after_request {
            return Poll::Pending;
        }
        Pin::new(&mut this.reader).poll_read(cx, buf)
    }
}

impl AsyncWrite for ScriptedDuplex {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.written.lock().unwrap().extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[derive(Debug, Clone)]
enum RequestDigest {
    Held,
    Unknown([u8; 32]),
}

#[derive(Debug, Clone)]
struct ServeCase {
    digest: RequestDigest,
    accept: u8,
    /// Deliver only this many request bytes (33 = complete).
    deliver: usize,
    schedule: Vec<usize>,
    /// After the delivered bytes: idle-open (true) or EOF (false).
    idle_after: bool,
}

fn serve_case() -> impl Strategy<Value = ServeCase> {
    (
        prop_oneof![3 => Just(RequestDigest::Held), 1 => any::<[u8; 32]>().prop_map(RequestDigest::Unknown)],
        any::<u8>(),
        prop_oneof![6 => Just(33usize), 1 => 0usize..33],
        prop::collection::vec(0usize..40, 1..5),
        any::<bool>(),
    )
        .prop_map(|(digest, accept, deliver, schedule, idle_after)| ServeCase {
            digest,
            accept,
            deliver,
            schedule,
            idle_after,
        })
}

/// A Memory-serving gate holding `held`, whose serve deadline is `timing`'s.
fn serve_gate(held: &[u8], timing: Timing) -> Arc<ServeGate> {
    let supplier = Arc::new(MemoryNarSupplier::new([held.to_vec()]));
    let budget = ServeBudget {
        max_nar_bytes_uncompressed_nar: 1 << 20,
        max_inflight_bytes_uncompressed_nar: 1 << 30,
        max_serve_duration: timing.serve_deadline,
    };
    Arc::new(ServeGate::new(
        budget,
        supplier,
        TaskSupervisorHandle::disconnected(),
    ))
}

fn check_serve(
    rt: &tokio::runtime::Runtime,
    gate: &Arc<ServeGate>,
    held: &[u8],
    case: &ServeCase,
    timing: Timing,
) -> Result<(), String> {
    let held_id = Blake3Digest::from_raw_nar(held);
    let digest = match &case.digest {
        RequestDigest::Held => *held_id.as_bytes(),
        RequestDigest::Unknown(bytes) => *bytes,
    };
    let mut request = digest.to_vec();
    request.push(case.accept);
    request.truncate(case.deliver);
    let written = Arc::new(Mutex::new(Vec::new()));
    let socket = ScriptedDuplex {
        reader: ScriptedReader::new(request, case.schedule.clone(), None),
        idle_after_request: case.idle_after,
        written: Arc::clone(&written),
    };
    let peer = libp2p::identity::Keypair::ed25519_from_bytes([7u8; 32])
        .expect("keypair")
        .public()
        .to_peer_id();

    let finished = rt.block_on(async {
        tokio::time::timeout(
            timing.serve_deadline + timing.hang,
            serve_stream(socket, Arc::clone(gate), peer),
        )
        .await
    });
    if finished.is_err() {
        return Err("serve_stream HUNG past its deadline".into());
    }
    let wire = written.lock().unwrap().clone();

    if case.deliver < 33 {
        return if wire.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "a {}-byte request got {} response bytes",
                case.deliver,
                wire.len()
            ))
        };
    }
    let Some(&status) = wire.first() else {
        // A complete request the server could not answer before the requester
        // went away is allowed only when the requester EOF'd (hung up).
        return if case.idle_after {
            Err("a complete, still-interested request got no response".into())
        } else {
            Ok(())
        };
    };
    let held_digest = matches!(case.digest, RequestDigest::Held) || digest == *held_id.as_bytes();
    let servable = case.accept & ACCEPT_RAW != 0
        || (case.accept & (ACCEPT_ZSTD | peer_fabric::ACCEPT_LZ4) != 0
            && held.len() as u64 >= peer_fabric::ServeCodecPolicy::default().min_compress_bytes);
    match status {
        STATUS_NOT_HELD => {
            if held_digest {
                return Err("held digest answered NOT_HELD".into());
            }
            if wire.len() != 1 {
                return Err(format!("NOT_HELD carried {} extra bytes", wire.len() - 1));
            }
        }
        STATUS_DECLINED => {
            if !held_digest {
                return Err("unknown digest answered DECLINED, not NOT_HELD".into());
            }
            if servable {
                return Err(format!("servable accept {:#04x} was DECLINED", case.accept));
            }
        }
        STATUS_NAR => {
            if !held_digest || !servable {
                return Err(format!(
                    "NAR body for held={held_digest} accept={:#04x}",
                    case.accept
                ));
            }
            let codec_bit = match WireCodec::from_wire(wire[1]) {
                Some(WireCodec::Raw) => ACCEPT_RAW,
                Some(WireCodec::Zstd) => ACCEPT_ZSTD,
                Some(WireCodec::Lz4) => peer_fabric::ACCEPT_LZ4,
                None => return Err(format!("unknown served codec byte {}", wire[1])),
            };
            if case.accept & codec_bit == 0 {
                return Err(format!(
                    "served codec byte {} the accept mask {:#04x} never offered",
                    wire[1], case.accept
                ));
            }
            // A truncated body is legal only if the requester hung up (EOF) mid-serve.
            let mut reader = futures::io::Cursor::new(wire);
            let decoded = rt.block_on(read_response_streamed_since(
                &mut reader,
                Some(peer_fabric::SignedNarSize::from_verified_narinfo(
                    held.len() as u64,
                )),
                timing.idle,
                &held_id,
                std::time::Instant::now(),
                case.accept,
            ));
            match decoded {
                Ok(nar) if nar.bytes == held => {}
                Ok(_) => return Err("served body decoded to different bytes".into()),
                Err(error) if case.idle_after => {
                    return Err(format!("served body did not decode: {error}"));
                }
                Err(_) => {}
            }
        }
        other => return Err(format!("unknown response status byte {other}")),
    }
    Ok(())
}

#[test]
#[ignore = "BROAD fuzz tier (TASK-296 AC#2) - run via `just fuzz-smoke`, never the fast loop"]
fn fuzz_nar_serve_request_framing() {
    let rt = runtime();
    let held: Vec<u8> = b"a held NAR served to fuzzed requests ".repeat(120);
    // One gate per timing, so a RELAXED re-check also gets the relaxed deadline.
    let tight = serve_gate(&held, TIGHT);
    let relaxed = serve_gate(&held, RELAXED);
    fuzz_runner(128)
        .run(&serve_case(), |case| {
            under_both_timings(|timing| {
                let gate = if timing.serve_deadline == TIGHT.serve_deadline {
                    &tight
                } else {
                    &relaxed
                };
                check_serve(&rt, gate, &held, &case, timing)
            })
            .map_err(TestCaseError::fail)
        })
        .unwrap();
}
