//! The caching proxy request handler and its shared state.
//!
//! Flow for a cache request: consult armed faults (which may short-circuit),
//! then serve from the disk cache on a hit or fetch-and-cache on a miss. NARs
//! stream through a fixed buffer so a 110 MiB payload never sits whole in
//! memory; metadata (cache-info, narinfo) is small and handled in one shot.
//!
//! Fault discipline (the load-bearing invariant): the disk cache is always
//! written with upstream-correct bytes. Corrupt/truncate faults mutate only the
//! bytes handed to the *client*, so AC#3 integrity (never a partial/corrupt
//! cache entry, even under concurrency or an active fault) holds by
//! construction.

use crate::cache::DiskCache;
use crate::config::Config;
use crate::fault::{self, FaultConfig, Scope};
use crate::http::{self, Request};
use crate::kind::{Kind, classify};
use crate::record::{HISTORY_BYTES, HISTORY_ENTRIES, Log, Record};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Bytes streamed per read/write iteration for NAR bodies. Fixed so memory use
/// is O(1) in payload size - the "streams large NARs without whole-file
/// buffering" half of AC#3.
const STREAM_BUF: usize = 64 * 1024;

#[derive(Default)]
struct PendingGaps {
    sent: HashMap<String, Instant>,
    bytes: usize,
    dropped: u64,
}

impl PendingGaps {
    fn record(&mut self, url: String) {
        if let Some(time) = self.sent.get_mut(&url) {
            *time = Instant::now();
        } else if self.sent.len() >= HISTORY_ENTRIES || url.capacity() > HISTORY_BYTES - self.bytes
        {
            self.dropped += 1;
        } else {
            self.bytes += url.capacity();
            self.sent.insert(url, Instant::now());
        }
    }

    fn take(&mut self, url: &str) -> Option<Instant> {
        let (key, time) = self.sent.remove_entry(url)?;
        self.bytes -= key.capacity();
        Some(time)
    }
}

/// Shared, thread-safe proxy state.
pub struct State {
    /// Per cold fill, measured on the compressed wire, including HEAD misses.
    nar_fill_bytes: u64,
    nar_fill_timeout: std::time::Duration,
    pub config: Config,
    pub cache: DiskCache,
    pub faults: Mutex<FaultConfig>,
    pub log: Mutex<Log>,
    /// Keep a single serialized snapshot through the final downstream write.
    log_export: Mutex<()>,
    /// nar-url -> the instant the narinfo pointing at it was served. Feeds the
    /// gap oracle (narinfo -> nar request gap, per path).
    gaps: Mutex<PendingGaps>,
    /// Non-admin request handlers that have started but not yet appended their
    /// completion record. Admin observation never contributes to this count.
    in_flight: AtomicU64,
    /// Per-cold-path single-flight coordinator: collapses N concurrent misses
    /// for the SAME path into ONE upstream fetch (task-23). Distinct from
    /// `in_flight` above, which is a request COUNTER, not a coalescer.
    single_flight: Arc<SingleFlight>,
    /// Mode 9 bookkeeping, reset whenever the faults are replaced.
    hold: Mutex<Hold>,
}

/// Which stream/request took an armed hold, and where it stopped.
#[derive(Debug, Default)]
struct Hold {
    /// A NAR stream has taken this arming; later streams pass through.
    claimed: bool,
    /// Client bytes sent when the holding NAR stream stopped.
    held_at: Option<u64>,
    /// A narinfo request has taken this arming; later narinfo requests pass through.
    narinfo_claimed: bool,
    /// Request path of the currently held narinfo, if one has stopped.
    narinfo_held: Option<String>,
}

impl State {
    pub fn new(config: Config) -> std::io::Result<Arc<State>> {
        if config.downstream_write_idle.is_zero() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "downstream write-idle timeout must be nonzero",
            ));
        }
        let cache = DiskCache::new(config.cache_dir.clone())?;
        Ok(Arc::new(State {
            // Leave headroom for large real-cache fixtures. Fault-injected
            // holds and throttling are excluded from the five-minute budget.
            nar_fill_bytes: 1 << 30,
            nar_fill_timeout: std::time::Duration::from_secs(300),
            config,
            cache,
            faults: Mutex::new(FaultConfig::default()),
            log: Mutex::new(Log::default()),
            log_export: Mutex::new(()),
            gaps: Mutex::new(PendingGaps::default()),
            in_flight: AtomicU64::new(0),
            single_flight: Arc::new(SingleFlight::default()),
            hold: Mutex::new(Hold::default()),
        }))
    }

    /// Number of non-admin handlers whose completion record is not yet visible.
    pub fn in_flight(&self) -> u64 {
        self.in_flight.load(Ordering::SeqCst)
    }

    /// Client bytes at which the armed NAR hold stopped a stream, if one has.
    pub fn held_at(&self) -> Option<u64> {
        self.hold.lock().unwrap().held_at
    }

    /// Request path at which the armed narinfo hold stopped a request, if one has.
    pub fn held_narinfo(&self) -> Option<String> {
        self.hold.lock().unwrap().narinfo_held.clone()
    }

    /// Replace the active faults; a new arming of the holds starts unclaimed.
    fn set_faults(&self, faults: FaultConfig) {
        *self.faults.lock().unwrap() = faults;
        *self.hold.lock().unwrap() = Hold::default();
    }

    /// Take the armed NAR hold for the calling stream (at most one per arming).
    fn claim_hold(&self, sent: u64) -> bool {
        let mut hold = self.hold.lock().unwrap();
        if hold.claimed {
            return false;
        }
        hold.claimed = true;
        hold.held_at = Some(sent);
        true
    }

    /// Block until the NAR hold fault is cleared from the active faults.
    fn wait_hold_released(&self) {
        while self.faults.lock().unwrap().hold_nar_at_bytes.is_some() {
            std::thread::sleep(HOLD_RELEASE_POLL);
        }
    }

    /// Take the armed narinfo hold for the calling request (at most one per arming).
    fn claim_narinfo_hold(&self, path: &str) -> bool {
        let mut hold = self.hold.lock().unwrap();
        if hold.narinfo_claimed {
            return false;
        }
        hold.narinfo_claimed = true;
        hold.narinfo_held = Some(path.to_string());
        true
    }

    /// Block until the narinfo hold fault is cleared from the active faults.
    fn wait_narinfo_hold_released(&self) {
        while self.faults.lock().unwrap().hold_narinfo {
            std::thread::sleep(HOLD_RELEASE_POLL);
        }
    }
}

/// How often a held NAR stream checks whether its hold was released. Bounds the
/// resume latency only; nothing waits on it otherwise.
const HOLD_RELEASE_POLL: std::time::Duration = std::time::Duration::from_millis(20);

/// Keeps [`State::in_flight`] correct on every exit path, including panics.
struct InFlightGuard<'a> {
    count: &'a AtomicU64,
}

impl<'a> InFlightGuard<'a> {
    fn enter(count: &'a AtomicU64) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self { count }
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        let previous = self.count.fetch_sub(1, Ordering::SeqCst);
        debug_assert!(previous > 0, "in-flight proxy request count underflow");
    }
}

/// Per-cold-path single-flight coordinator for NAR and metadata misses (task-23).
///
/// The FIRST concurrent miss for a given resolved disk path becomes the LEADER
/// and performs the one upstream fetch; every other concurrent miss for the
/// SAME path becomes a WAITER that blocks until the leader has committed, then
/// serves the committed entry as an ordinary cache HIT instead of fetching
/// upstream itself. So N concurrent misses for one cold path cause exactly ONE
/// upstream fetch.
///
/// Keyed by the resolved disk path, so DIFFERENT paths never block each other -
/// this coalesces redundant work WITHOUT serialising unrelated fetches.
///
/// Deliberately narrow: this layer decides only WHO fetches. It does not touch
/// the egress path, so every request (leader and waiter alike) still runs the
/// normal hit/miss serve code that applies fault injection to its OWN client
/// stream. Coalescing therefore cannot let a waiter bypass a
/// truncate/corrupt/throttle fault, and the cache still receives only
/// upstream-correct bytes from the single leader (AC#3 integrity unchanged).
///
/// Known NAR limit (blast radius): same-path waiters block on the SINGLE leader's
/// liveness with no independent deadline, so a slow leader stalls its whole
/// same-path herd for as long as it runs. It is bounded, not unbounded - the
/// leader's upstream read is capped by the 60 s idle timeout in
/// `http::upstream_get`, and a blocked downstream write is capped by the
/// configured write-idle timeout. A lost downstream does not cancel cache fill
/// or continue pacing it with an egress fault. A failed upstream abandons the
/// entry and a waiter re-leads - but a
/// slow-drip upstream can keep the leader (and thus the herd) alive past that
/// per-read idle bound. Acceptable for a localhost test fixture; noted so it is
/// a known property, not a surprise.
#[derive(Default)]
struct SingleFlight {
    inflight: Mutex<HashMap<PathBuf, Arc<Flight>>>,
}

/// One in-progress leader fetch that waiters block on. `done` flips true exactly
/// once, when the leader's [`LeaseGuard`] is dropped (after commit OR failure).
struct Flight {
    done: Mutex<bool>,
    // Bounded metadata replies are shared even on failure. Only overlapping
    // callers see errors; the next independent miss retries immediately.
    metadata: std::sync::OnceLock<Arc<MetadataReply>>,
    ready: Condvar,
}

/// The result of trying to claim a cold path.
enum Lease {
    /// This request is the leader and must perform the upstream fetch. The guard
    /// wakes every waiter (and clears the map entry) when dropped, so it MUST be
    /// held until AFTER the cache commit.
    Lead(LeaseGuard),
    /// Another request led and has now finished. Metadata callers share its
    /// buffered response. NAR callers re-check the cache
    /// (a committed leader makes it a hit; a failed leader leaves it a miss to
    /// retry as a fresh leader).
    Waited(Arc<Flight>),
}

/// Held by the leader across the whole fetch + commit. Dropping it removes the
/// map entry and wakes every waiter - so it must outlive the commit, else a
/// waiter could wake to a not-yet-committed (still-missing) file.
struct LeaseGuard {
    sf: Arc<SingleFlight>,
    path: PathBuf,
    flight: Arc<Flight>,
}

impl SingleFlight {
    /// Claim `path` as leader, or block until the current leader for `path`
    /// finishes and return [`Lease::Waited`].
    fn lease(self: &Arc<Self>, path: &Path) -> Lease {
        let mut map = self.inflight.lock().unwrap();
        if let Some(flight) = map.get(path).cloned() {
            // Someone is already fetching this path: wait for them, holding no
            // map lock so other paths stay unblocked.
            drop(map);
            let mut done = flight.done.lock().unwrap();
            while !*done {
                done = flight.ready.wait(done).unwrap();
            }
            drop(done);
            Lease::Waited(flight)
        } else {
            let flight = Arc::new(Flight {
                done: Mutex::new(false),
                metadata: std::sync::OnceLock::new(),
                ready: Condvar::new(),
            });
            map.insert(path.to_path_buf(), Arc::clone(&flight));
            Lease::Lead(LeaseGuard {
                sf: Arc::clone(self),
                path: path.to_path_buf(),
                flight,
            })
        }
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        // Remove the entry FIRST, then signal done and wake waiters. A brand-new
        // miss arriving after the commit finds no entry AND a committed file, so
        // it serves the hit without ever leasing; existing waiters re-check the
        // cache on wake.
        self.sf.inflight.lock().unwrap().remove(&self.path);
        *self.flight.done.lock().unwrap() = true;
        self.flight.ready.notify_all();
    }
}

/// What one served request produced, before it becomes a log [`Record`].
struct Outcome {
    status: u16,
    bytes_sent: u64,
    upstream: bool,
    fault: Option<String>,
    gap_ms: Option<f64>,
}

impl Outcome {
    fn served(status: u16, bytes_sent: u64, upstream: bool) -> Self {
        Outcome {
            status,
            bytes_sent,
            upstream,
            fault: None,
            gap_ms: None,
        }
    }
}

/// Entry point: handle one request on `stream`.
pub fn handle(state: &Arc<State>, request: Request, mut stream: TcpStream) {
    if let Err(error) = stream.set_write_timeout(Some(state.config.downstream_write_idle)) {
        eprintln!("testproxy: cannot install downstream write-idle bound: {error}");
        return;
    }
    let path = request.path().to_string();

    // Admin endpoints are the fixture's control/observability surface; they are
    // deliberately NOT logged as cache traffic (that would pollute the oracle).
    if path.starts_with("/__testproxy/") {
        admin(state, &request, &mut stream);
        return;
    }
    let _in_flight = InFlightGuard::enter(&state.in_flight);

    let kind = classify(&path);
    let seq = state.log.lock().unwrap().next_seq();
    let faults = state.faults.lock().unwrap().clone();
    let started = Instant::now();
    let start_unix_ms = now_unix_ms();

    let outcome = serve(state, &request, kind, &faults, &mut stream);

    let record = Record {
        seq,
        kind,
        path,
        method: request.method.clone(),
        status: outcome.status,
        bytes_sent: outcome.bytes_sent,
        upstream: outcome.upstream,
        fault: outcome.fault,
        start_unix_ms,
        duration_ms: started.elapsed().as_secs_f64() * 1000.0,
        gap_ms: outcome.gap_ms,
    };
    state.log.lock().unwrap().push(record);
}

/// Apply faults then serve. Returns the outcome to log.
fn serve(
    state: &Arc<State>,
    request: &Request,
    kind: Kind,
    faults: &FaultConfig,
    stream: &mut TcpStream,
) -> Outcome {
    // Mode 3: connection reset - abandon the socket with no valid HTTP response.
    if faults.resets(kind) {
        let _ = stream.shutdown(Shutdown::Both);
        return Outcome {
            status: 0,
            bytes_sent: 0,
            upstream: false,
            fault: Some("connection-reset".into()),
            gap_ms: None,
        };
    }

    // Mode 2: HTTP 500/503.
    if let Some(code) = faults.http_error_for(kind) {
        let _ = http::write_response(stream, code, "text/plain", b"fault: http error\n");
        let mut outcome = Outcome::served(code, 0, false);
        outcome.fault = Some(format!("http-error-{code}"));
        return outcome;
    }

    // Mode 7: upstream unreachable - fast, clean gateway failure, no upstream
    // contacted (models "stop the container").
    if faults.unreachable {
        let _ = http::write_response(stream, 502, "text/plain", b"fault: upstream unreachable\n");
        let mut outcome = Outcome::served(502, 0, false);
        outcome.fault = Some("unreachable".into());
        return outcome;
    }

    // Mode 10: hold one narinfo request before writing any response until the
    // fault is cleared, so a crash harness can kill the daemon while the narinfo
    // request is provably in flight.
    let held_narinfo =
        kind == Kind::Narinfo && faults.hold_narinfo && state.claim_narinfo_hold(request.path());
    if held_narinfo {
        state.wait_narinfo_hold_released();
    }

    // Mode 1: added latency, per path-kind. Applied before serving (hit or
    // miss alike) and tagged in the log so the bite has an in-process oracle
    // as well as the wall-clock one.
    let latency_applied = faults.latency_for(kind).inspect(|delay| {
        std::thread::sleep(*delay);
    });

    let mut outcome = match kind {
        Kind::CacheInfo => serve_metadata(state, request, kind, faults, stream),
        Kind::Narinfo => serve_metadata(state, request, kind, faults, stream),
        Kind::Nar => serve_nar(state, request, faults, stream),
        Kind::Other => serve_passthrough(state, request, stream),
    };
    if outcome.fault.is_none() {
        if held_narinfo {
            outcome.fault = Some("held-narinfo".to_string());
        } else if latency_applied.is_some() {
            outcome.fault = Some(format!("latency-{}", kind.as_str()));
        }
    }
    outcome
}

/// The bound on an upstream metadata body held in memory. A narinfo is a few
/// hundred bytes; 1 MiB is generous and keeps a misbehaving upstream from
/// ballooning the proxy's memory.
const METADATA_BODY_LIMIT: usize = 1024 * 1024;

/// Ingest an upstream metadata body, BOUNDED at [`METADATA_BODY_LIMIT`] and -
/// where the upstream declared a Content-Length - required to match it
/// EXACTLY. A short read is not a cacheable object: committing it would serve a
/// truncated narinfo as a self-consistent "complete" 200 on the next hit and
/// poison every test that trusts this mock. A clean EOF without a declared
/// length stays legitimate (close-delimited; the Nix client is the hash
/// arbiter), and chunked framing is already refused at the fetch (http.rs).
fn read_metadata_body(body: &mut dyn Read, declared_len: Option<u64>) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    // Read one byte PAST the bound so an over-limit body is an error, never a
    // silently truncated "valid" object.
    body.take(METADATA_BODY_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > METADATA_BODY_LIMIT {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "metadata body exceeds the size bound",
        ));
    }
    if let Some(len) = declared_len
        && len != bytes.len() as u64
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "metadata body does not match the declared Content-Length",
        ));
    }
    Ok(bytes)
}

enum MetadataReply {
    Body(Vec<u8>),
    Forward(u16, Vec<u8>),
    Error(u16, &'static [u8]),
}

fn fetch_metadata(state: &State, path: &str, disk: &Path) -> MetadataReply {
    let mut resp = match http::upstream_get(&state.config.upstream, path) {
        Ok(resp) => resp,
        Err(err) => {
            eprintln!("testproxy: upstream fetch failed for {path}: {err}");
            return MetadataReply::Error(502, b"upstream error\n");
        }
    };
    let declared_len = resp.content_length();
    let bytes = match read_metadata_body(&mut resp.body, declared_len) {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!("testproxy: upstream metadata rejected for {path}: {err}");
            return MetadataReply::Error(502, b"upstream read error\n");
        }
    };
    if resp.status != 200 {
        return MetadataReply::Forward(resp.status, bytes);
    }
    if let Err(err) = state.cache.store_small(disk, &bytes) {
        eprintln!("testproxy: cache write failed for {path}: {err}");
        return MetadataReply::Error(500, b"cache write error\n");
    }
    MetadataReply::Body(bytes)
}

/// Release the lease before applying faults or writing to any downstream.
fn metadata_reply(state: &State, path: &str, disk: &Path) -> (Arc<MetadataReply>, bool) {
    if let Some(bytes) = state.cache.read_small(disk) {
        return (Arc::new(MetadataReply::Body(bytes)), false);
    }
    match state.single_flight.lease(disk) {
        Lease::Lead(guard) => {
            // A previous leader may have committed between miss and lease.
            let (reply, upstream) = match state.cache.read_small(disk) {
                Some(bytes) => (MetadataReply::Body(bytes), false),
                None => (fetch_metadata(state, path, disk), true),
            };
            let reply = guard.flight.metadata.get_or_init(|| Arc::new(reply));
            (Arc::clone(reply), upstream)
        }
        Lease::Waited(flight) => {
            let reply = flight.metadata.get().cloned().unwrap_or_else(|| {
                Arc::new(MetadataReply::Error(502, b"metadata fetch abandoned\n"))
            });
            (reply, false)
        }
    }
}

/// Serve small metadata (cache-info / narinfo): buffered, cached, gap-tracked.
/// The cache-info body is passed through verbatim - Priority/WantMassQuery are
/// never rewritten (substituter-ordering scenarios depend on them).
fn serve_metadata(
    state: &Arc<State>,
    request: &Request,
    kind: Kind,
    faults: &FaultConfig,
    stream: &mut TcpStream,
) -> Outcome {
    let disk = match state.cache.resolve(request.path()) {
        Some(disk) => disk,
        None => {
            let _ = http::write_response(stream, 400, "text/plain", b"bad path\n");
            return Outcome::served(400, 0, false);
        }
    };

    let (reply, upstream) = metadata_reply(state, request.path(), &disk);
    let body = match reply.as_ref() {
        MetadataReply::Body(bytes) => bytes.as_slice(),
        MetadataReply::Forward(status, bytes) => {
            let sent = write_body(stream, request, *status, "application/octet-stream", bytes);
            return Outcome::served(*status, sent, upstream);
        }
        MetadataReply::Error(status, bytes) => {
            write_body(stream, request, *status, "text/plain", bytes);
            return Outcome::served(*status, 0, upstream);
        }
    };

    // Gap oracle: remember when this narinfo (which points at a nar) was served.
    if kind == Kind::Narinfo
        && let Some(nar_url) = nar_url_from_narinfo(body)
    {
        state.gaps.lock().unwrap().record(nar_url);
    }

    // Mode 6: wrong/stale narinfo (client-facing only; the cache keeps the
    // correct bytes so a later fault-off request still hits a clean entry).
    let wrong = (kind == Kind::Narinfo && faults.wrong_narinfo).then(|| fault::wrong_narinfo(body));
    let bytes_sent = write_body(
        stream,
        request,
        200,
        content_type_for(kind),
        wrong.as_deref().unwrap_or(body),
    );
    let mut outcome = Outcome::served(200, bytes_sent, upstream);
    outcome.fault = wrong.map(|_| "wrong-narinfo".to_string());
    outcome
}

/// Serve a NAR: streamed, cached on miss, with truncate/corrupt egress faults.
fn serve_nar(
    state: &Arc<State>,
    request: &Request,
    faults: &FaultConfig,
    stream: &mut TcpStream,
) -> Outcome {
    let disk = match state.cache.resolve(request.path()) {
        Some(disk) => disk,
        None => {
            let _ = http::write_response(stream, 400, "text/plain", b"bad path\n");
            return Outcome::served(400, 0, false);
        }
    };

    // Gap oracle: time since the narinfo that referenced this NAR was served.
    let nar_key = request.path().trim_start_matches('/').to_string();
    let gap_ms = state
        .gaps
        .lock()
        .unwrap()
        .take(&nar_key)
        .map(|since| since.elapsed().as_secs_f64() * 1000.0);

    // Establish the byte source: cache hit (file) or upstream miss (stream + a
    // cache writer that captures the correct bytes). Concurrent misses for the
    // same cold path are COALESCED (task-23): the first miss leads the single
    // upstream fetch, and same-path waiters block until it commits, then serve
    // the committed file as a hit - exactly one upstream fetch for N concurrent
    // same-path misses. `lease_guard`, when set, is the leader's single-flight
    // lease; it is dropped only AFTER the commit below so a woken waiter always
    // finds a committed (not half-written) file.
    let mut lease_guard: Option<LeaseGuard> = None;
    let mut fill_deadline = None;
    let (mut source, total_len, upstream, mut writer): (
        Box<dyn Read + Send>,
        Option<u64>,
        bool,
        Option<crate::cache::CacheWriter>,
    ) = loop {
        // Fast path: a hit needs neither a fetch nor a lease.
        if let Some((file, len)) = state.cache.open(&disk) {
            break (Box::new(file), Some(len), false, None);
        }
        match state.single_flight.lease(&disk) {
            // A previous leader for this path just finished; re-check the cache.
            // A committed leader turns the next iteration into a hit; a leader
            // that failed to commit leaves the path cold, so this request then
            // tries to lead the retry itself (bounded: each request leads at
            // most once, so a persistently-failing upstream costs at most N
            // sequential attempts, never an unbounded storm).
            Lease::Waited(_) => continue,
            Lease::Lead(guard) => {
                // Double-check under leadership: a prior leader may have
                // committed between our miss above and acquiring this lease.
                if let Some((file, len)) = state.cache.open(&disk) {
                    break (Box::new(file), Some(len), false, None);
                }
                match http::upstream_get(&state.config.upstream, request.path()) {
                    Ok(mut resp) if resp.status == 200 => {
                        let len = resp.content_length();
                        let mut deadline =
                            resp.nar_deadline.take().expect("successful NAR watchdog");
                        if len.is_some_and(|n| n > state.nar_fill_bytes)
                            || deadline.begin_fill(state.nar_fill_timeout, stream).is_err()
                        {
                            drop(guard);
                            let _ =
                                http::write_head(stream, 502, &[("Content-Length", "0".into())]);
                            return Outcome::served(502, 0, true);
                        }
                        fill_deadline = Some(deadline);
                        let writer = match state.cache.begin_write() {
                            Ok(writer) => writer,
                            Err(err) => {
                                eprintln!("testproxy: cache writer failed: {err}");
                                let _ = http::write_response(
                                    stream,
                                    500,
                                    "text/plain",
                                    b"cache error\n",
                                );
                                return Outcome::served(500, 0, true);
                            }
                        };
                        // Hold the lease through streaming + commit; waiters wake
                        // only once the guard drops after the commit below.
                        lease_guard = Some(guard);
                        break (resp.body, len, true, Some(writer));
                    }
                    // A non-200 or a fetch error is NOT cached: drop the lease
                    // (waking waiters to retry) and report the failure to this
                    // client. Waiters thus observe the same failure, never a
                    // false success.
                    Ok(resp) => {
                        drop(guard);
                        return forward_status(stream, request, resp);
                    }
                    Err(err) => {
                        drop(guard);
                        eprintln!(
                            "testproxy: upstream fetch failed for {}: {err}",
                            request.path()
                        );
                        let _ =
                            http::write_response(stream, 502, "text/plain", b"upstream error\n");
                        return Outcome::served(502, 0, true);
                    }
                }
            }
        }
    };

    // Advertise the FULL length even under truncation, so the client detects a
    // short read (that is the point of the truncate fault).
    let mut headers = vec![("Content-Type", content_type_for(Kind::Nar).to_string())];
    if let Some(len) = total_len {
        headers.push(("Content-Length", len.to_string()));
    }
    if http::write_head(stream, 200, &headers).is_err() {
        return Outcome::served(200, 0, upstream); // client vanished before body
    }

    // Truncation point in client bytes; requires a known length.
    let truncate_at = match (faults.truncate_nar_pct, total_len) {
        (Some(pct), Some(len)) => Some(len * u64::from(pct.min(100)) / 100),
        _ => None,
    };

    let mut client_sent: u64 = 0;
    let mut client_open = !request.is_head();
    let mut truncated = false;
    let mut held = false;
    let mut cache_failed = false;
    // Bytes actually received from upstream, and whether the upstream stream
    // ended abnormally (a read error). A premature EOF is detected by comparing
    // `received` to the declared length after the loop (codex re-gate #2b).
    let mut received: u64 = 0;
    let mut source_error = false;
    let mut buf = [0u8; STREAM_BUF];

    // HEAD, a truncated response or a lost client leaves no consumer on
    // cache hits. On misses the writer still needs every upstream byte.
    while client_open || writer.is_some() {
        // A close-delimited response needs one lookahead byte to distinguish
        // exact EOF from overflow. Never write that byte to disk or egress.
        let read = if let Some(deadline) = &fill_deadline {
            let remaining = state.nar_fill_bytes - received;
            let count = remaining.saturating_add(1).min(buf.len() as u64) as usize;
            deadline.check().and_then(|()| {
                let n = source.read(&mut buf[..count])?;
                deadline.check()?;
                if n as u64 > remaining {
                    return Err(std::io::Error::other("NAR exceeds wire byte limit"));
                }
                Ok(n)
            })
        } else {
            source.read(&mut buf)
        };
        let n = match read {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) => {
                eprintln!("testproxy: source read error for {}: {err}", request.path());
                source_error = true;
                break;
            }
        };
        received += n as u64;
        let chunk = &buf[..n];

        // Cache always gets the full, correct bytes.
        if let Some(writer) = writer.as_mut()
            && let Err(err) = writer.write_all(chunk)
        {
            eprintln!("testproxy: cache write error: {err}");
            // Abandon the entry rather than commit a short one; the tmp file is
            // cleaned when the writer is dropped uncommitted below.
            cache_failed = true;
            break;
        }

        // Client egress, subject to truncate + corrupt.
        if client_open {
            let allow = match truncate_at {
                Some(limit) if client_sent + n as u64 > limit => (limit - client_sent) as usize,
                _ => n,
            };
            let out_slice = &chunk[..allow];
            let out_bytes = if faults.corrupt_nar {
                fault::corrupt_chunk(out_slice)
            } else {
                out_slice.to_vec()
            };
            if let Err(error) = stream.write_all(&out_bytes) {
                eprintln!(
                    "testproxy: downstream write failed for {}: {error}",
                    request.path()
                );
                let _ = stream.shutdown(Shutdown::Both);
                client_open = false; // client gone; keep filling the cache
            } else {
                client_sent += allow as u64;
            }
            if allow < n {
                truncated = true;
                client_open = false;
            }
        }

        // Mode 9: hold the stream at a byte offset until the fault is cleared.
        if client_open
            && !held
            && faults.hold_nar_at_bytes.is_some_and(|at| client_sent >= at)
            && state.claim_hold(client_sent)
        {
            held = true;
            if let Some(deadline) = &mut fill_deadline {
                deadline.during_fault(|| state.wait_hold_released());
            } else {
                state.wait_hold_released();
            }
        }

        // Mode 8: bandwidth throttle - pace the stream so a mid-transfer crash
        // (SIGKILL/SIGSTOP at N% of a NAR) has a WIDE, deterministic window to
        // land in. Without it a 110 MiB loopback transfer completes faster than
        // an out-of-process observer can catch it mid-flight. Paced on `n` (the
        // bytes moved this iteration, cache + client) so the tmp file grows at
        // the throttled rate too, which is what the crash harness observes.
        // Once egress is gone, its fault must not delay the shared cache fill.
        if client_open
            && let Some(bps) = faults.throttle_nar_bps
            && bps > 0
            && n > 0
        {
            let throttle =
                || std::thread::sleep(std::time::Duration::from_secs_f64(n as f64 / bps as f64));
            if let Some(deadline) = &mut fill_deadline {
                deadline.during_fault(throttle);
            } else {
                throttle();
            }
        }
    }

    // Publish the cache entry only if the WHOLE upstream body was captured
    // cleanly. A premature EOF (fewer bytes than the declared Content-Length), a
    // source read error, or a cache write error must NOT commit - else a short
    // NAR would be cached and served as a self-consistent "complete" 200 on the
    // next hit (codex re-gate #2b). No declared length -> a clean EOF is complete
    // (close-delimited; the Nix client is still the NarHash arbiter).
    if let Some(writer) = writer.take() {
        let incomplete = total_len.is_some_and(|len| received != len);
        if cache_failed || source_error || incomplete {
            if incomplete {
                eprintln!(
                    "testproxy: premature EOF for {} ({received} of {} bytes); not caching",
                    request.path(),
                    total_len.unwrap_or(0)
                );
            }
            drop(writer);
        } else if let Err(err) = writer.commit(&disk) {
            eprintln!(
                "testproxy: cache commit failed for {}: {err}",
                request.path()
            );
        }
    }

    // Release the single-flight lease now the entry is committed (or abandoned),
    // waking same-path waiters onto the finished result. Dropping it here rather
    // than at function exit means waiters do not also wait out this leader's
    // final response teardown to its own client.
    drop(lease_guard.take());

    let fault = if truncated {
        // A deliberately short body: close hard so the client sees a truncated
        // transfer rather than a clean end.
        let _ = stream.shutdown(Shutdown::Both);
        Some("truncated-nar".to_string())
    } else {
        let _ = stream.flush();
        if faults.corrupt_nar {
            Some("corrupt-nar".to_string())
        } else if held {
            Some("held-nar".to_string())
        } else {
            None
        }
    };

    Outcome {
        status: 200,
        bytes_sent: client_sent,
        upstream,
        fault,
        gap_ms,
    }
}

/// Pass an unrecognised path straight through, uncached.
fn serve_passthrough(state: &Arc<State>, request: &Request, stream: &mut TcpStream) -> Outcome {
    match http::upstream_get(&state.config.upstream, request.path()) {
        Ok(resp) => forward_status(stream, request, resp),
        Err(_) => {
            let _ = http::write_response(stream, 502, "text/plain", b"upstream error\n");
            Outcome::served(502, 0, true)
        }
    }
}

/// Buffer only a bounded, complete response before committing its status.
fn forward_status(
    stream: &mut TcpStream,
    request: &Request,
    mut resp: http::UpstreamResponse,
) -> Outcome {
    let declared_len = resp.content_length();
    match read_metadata_body(&mut resp.body, declared_len) {
        Ok(body) => {
            let bytes = write_body(
                stream,
                request,
                resp.status,
                "application/octet-stream",
                &body,
            );
            Outcome::served(resp.status, bytes, true)
        }
        Err(_) => {
            let bytes = write_body(stream, request, 502, "text/plain", b"upstream read error\n");
            Outcome::served(502, bytes, true)
        }
    }
}

/// Write a small body, honouring HEAD (headers only). Returns bytes sent.
fn write_body(
    stream: &mut TcpStream,
    request: &Request,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> u64 {
    if request.is_head() {
        let headers = [
            ("Content-Type", content_type.to_string()),
            ("Content-Length", body.len().to_string()),
        ];
        let _ = http::write_head(stream, status, &headers);
        0
    } else if http::write_response(stream, status, content_type, body).is_ok() {
        body.len() as u64
    } else {
        0
    }
}

fn content_type_for(kind: Kind) -> &'static str {
    match kind {
        Kind::CacheInfo => "text/x-nix-cache-info",
        Kind::Narinfo => "text/x-nix-narinfo",
        Kind::Nar => "application/x-nix-nar",
        Kind::Other => "application/octet-stream",
    }
}

/// Extract the `URL:` (nar path) from a narinfo body, for gap tracking.
fn nar_url_from_narinfo(body: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    for line in text.lines() {
        if let Some(url) = line.strip_prefix("URL:") {
            return Some(url.trim().to_string());
        }
    }
    None
}

fn now_unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

// ---- admin surface (control + observability for the e2e harness, task-5) ----

fn admin(state: &Arc<State>, request: &Request, stream: &mut impl Write) {
    let path = request.path();
    match (request.method.as_str(), path) {
        ("GET", "/__testproxy/stats") => {
            let mut stats = state.log.lock().unwrap().stats();
            stats.dropped_gaps = state.gaps.lock().unwrap().dropped;
            let json = stats.to_json();
            let _ = http::write_response(stream, 200, "application/json", json.as_bytes());
        }
        ("GET", "/__testproxy/log") => {
            let Ok(_export) = state.log_export.try_lock() else {
                let _ = http::write_response(stream, 503, "text/plain", b"log export in progress");
                return;
            };
            let json = {
                let gaps_complete = state.gaps.lock().unwrap().dropped == 0;
                let log = state.log.lock().unwrap();
                (gaps_complete && log.stats().dropped_records == 0).then(|| log.to_json())
            };
            let Some(json) = json else {
                let _ = http::write_response(stream, 503, "text/plain", b"incomplete request log");
                return;
            };
            let _ = http::write_response(stream, 200, "application/json", json.as_bytes());
        }
        ("GET", "/__testproxy/in-flight") => {
            let json = format!("{{\"in_flight\":{}}}", state.in_flight());
            let _ = http::write_response(stream, 200, "application/json", json.as_bytes());
        }
        ("GET", "/__testproxy/held") => {
            let held_at = state
                .held_at()
                .map_or_else(|| "null".to_string(), |at| at.to_string());
            let narinfo_held = state
                .held_narinfo()
                .map_or_else(|| "null".to_string(), |path| crate::json::quote(&path));
            let json = format!("{{\"held_at\":{held_at},\"narinfo_held\":{narinfo_held}}}");
            let _ = http::write_response(stream, 200, "application/json", json.as_bytes());
        }
        ("POST", "/__testproxy/reset") => {
            state.log.lock().unwrap().clear();
            *state.gaps.lock().unwrap() = PendingGaps::default();
            let _ = http::write_response(stream, 200, "application/json", b"{\"ok\":true}");
        }
        ("POST", "/__testproxy/faults/clear") => {
            state.set_faults(FaultConfig::default());
            let _ = http::write_response(stream, 200, "application/json", b"{\"ok\":true}");
        }
        ("POST", "/__testproxy/faults") => match parse_faults(request.query().unwrap_or("")) {
            Ok(faults) => {
                state.set_faults(faults);
                let _ = http::write_response(stream, 200, "application/json", b"{\"ok\":true}");
            }
            Err(msg) => {
                let body = format!("{{\"ok\":false,\"error\":{}}}", crate::json::quote(&msg));
                let _ = http::write_response(stream, 400, "application/json", body.as_bytes());
            }
        },
        _ => {
            let _ = http::write_response(stream, 404, "text/plain", b"unknown admin endpoint\n");
        }
    }
}

/// Parse the fault admin query string into a [`FaultConfig`]. Unknown keys fail
/// fast so a typo in a scenario is a visible 400, not a silently-ignored fault.
fn parse_faults(query: &str) -> Result<FaultConfig, String> {
    let mut faults = FaultConfig::default();
    let mut http_error_code: Option<u16> = None;
    let mut http_error_kind: Option<Kind> = None;
    let mut reset_scope: Option<Scope> = None;

    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        match key {
            "latency_cache_info_ms" => insert_latency(&mut faults, Kind::CacheInfo, value)?,
            "latency_narinfo_ms" => insert_latency(&mut faults, Kind::Narinfo, value)?,
            "latency_nar_ms" => insert_latency(&mut faults, Kind::Nar, value)?,
            "http_error" => {
                http_error_code = Some(
                    value
                        .parse()
                        .map_err(|_| format!("bad http_error {value:?}"))?,
                )
            }
            "http_error_kind" => {
                http_error_kind =
                    Some(Kind::parse(value).ok_or_else(|| format!("bad kind {value:?}"))?)
            }
            "connection_reset" => {
                reset_scope = Some(if value == "all" || value.is_empty() {
                    Scope::All
                } else {
                    Scope::Only(Kind::parse(value).ok_or_else(|| format!("bad kind {value:?}"))?)
                })
            }
            "truncate_pct" => {
                faults.truncate_nar_pct = Some(
                    value
                        .parse()
                        .map_err(|_| format!("bad truncate_pct {value:?}"))?,
                )
            }
            "throttle_nar_bps" => {
                faults.throttle_nar_bps = Some(
                    value
                        .parse()
                        .map_err(|_| format!("bad throttle_nar_bps {value:?}"))?,
                )
            }
            "hold_nar_at_bytes" => {
                faults.hold_nar_at_bytes = Some(
                    value
                        .parse()
                        .map_err(|_| format!("bad hold_nar_at_bytes {value:?}"))?,
                )
            }
            "hold_narinfo" => faults.hold_narinfo = truthy(value),
            "corrupt_nar" => faults.corrupt_nar = truthy(value),
            "wrong_narinfo" => faults.wrong_narinfo = truthy(value),
            "unreachable" => faults.unreachable = truthy(value),
            other => return Err(format!("unknown fault param {other:?}")),
        }
    }

    if let Some(code) = http_error_code {
        let scope = http_error_kind.map(Scope::Only).unwrap_or(Scope::All);
        faults.http_error = Some((scope, code));
    }
    faults.connection_reset = reset_scope;
    Ok(faults)
}

fn insert_latency(faults: &mut FaultConfig, kind: Kind, value: &str) -> Result<(), String> {
    let ms: u64 = value
        .parse()
        .map_err(|_| format!("bad latency {value:?}"))?;
    faults
        .latency
        .insert(kind, std::time::Duration::from_millis(ms));
    Ok(())
}

fn truthy(value: &str) -> bool {
    matches!(value, "1" | "true" | "yes" | "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn security_sec33_one_log_export_until_write_finishes() {
        use std::sync::mpsc;
        use std::time::Duration;
        struct BlockedWriter(mpsc::Sender<()>, mpsc::Receiver<()>);
        impl Write for BlockedWriter {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                self.0.send(()).unwrap();
                self.1.recv_timeout(Duration::from_secs(5)).unwrap();
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let cache_dir = std::env::temp_dir().join(format!(
            "proxy-export-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        std::fs::create_dir(&cache_dir).unwrap();
        let state = State::new(Config {
            cache_dir: cache_dir.clone(),
            ..Config::default()
        })
        .unwrap();
        let request = |target: &str| Request {
            method: "GET".into(),
            target: target.into(),
            headers: vec![],
        };
        let get = |target: &str| {
            let mut response = Vec::new();
            admin(&state, &request(target), &mut response);
            response
        };
        // Block exactly after serialization, regardless of TCP buffer sizes.
        let (entered, waiting) = mpsc::channel();
        let (release, stalled) = mpsc::channel();
        let export = state.clone();
        let worker = std::thread::spawn(move || {
            admin(
                &export,
                &request("/__testproxy/log"),
                &mut BlockedWriter(entered, stalled),
            );
        });
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        let overlap = get("/__testproxy/log");
        let stats = get("/__testproxy/stats");
        release.send(()).unwrap();
        worker.join().unwrap();
        let retry = get("/__testproxy/log");
        std::fs::remove_dir_all(cache_dir).unwrap();
        assert!(stats.starts_with(b"HTTP/1.1 200"));
        assert!(retry.starts_with(b"HTTP/1.1 200"));
        assert!(
            overlap.starts_with(b"HTTP/1.1 503"),
            "second complete log serialized while first stalled"
        );
    }

    #[test]
    fn security_sec81_trickling_reader_cannot_pin_the_cold_fill_past_its_deadline() {
        use std::time::Duration;

        let addr = "127.0.0.1:0".parse().unwrap();
        let origin = crate::server::spawn(addr, |_, mut stream| {
            // Larger than loopback socket buffers without allocating a large body.
            let chunk = [7; STREAM_BUF];
            let headers = [("Content-Length", (1024 * STREAM_BUF).to_string())];
            http::write_head(&mut stream, 200, &headers).unwrap();
            for _ in 0..1024 {
                if stream.write_all(&chunk).is_err() {
                    break;
                }
            }
        })
        .unwrap();
        let cache_dir = std::env::temp_dir().join(format!(
            "proxy-trickle-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        std::fs::create_dir(&cache_dir).unwrap();
        let mut state = State::new(Config {
            cache_dir: cache_dir.clone(),
            upstream: format!("http://{}", origin.addr),
            downstream_write_idle: Duration::from_secs(10),
            ..Config::default()
        })
        .unwrap();
        Arc::get_mut(&mut state).unwrap().nar_fill_timeout = Duration::from_millis(500);
        let listener = std::net::TcpListener::bind(addr).unwrap();
        let mut reader = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let (stream, _) = listener.accept().unwrap();
        let request = Request {
            method: "GET".into(),
            target: "/nar/trickle.nar".into(),
            headers: vec![],
        };
        let proxy = state.clone();
        let (done, completion) = std::sync::mpsc::channel();
        let leader = std::thread::spawn(move || {
            handle(&proxy, request, stream);
            done.send(()).unwrap();
        });

        // Synchronize on real body bytes, then consume too little to release
        // a blocked bulk write. The ordinary write-idle timer is much longer.
        let mut prefix = [0; 1024];
        reader.read_exact(&mut prefix).unwrap();
        assert_eq!(prefix.last(), Some(&7));
        let end = Instant::now() + Duration::from_secs(2);
        let finished = loop {
            if completion.recv_timeout(Duration::from_millis(40)).is_ok() {
                break true;
            }
            if Instant::now() >= end {
                break false;
            }
            if reader.read_exact(&mut [0; 16]).is_err() {
                break completion.recv_timeout(Duration::from_secs(1)).is_ok();
            }
        };
        // Always release the red implementation before reporting failures.
        drop(reader);
        leader.join().unwrap();
        assert!(state.single_flight.inflight.lock().unwrap().is_empty());
        assert!(!cache_dir.join("nar/trickle.nar").exists());
        assert!(
            std::fs::read_dir(cache_dir.join(".tmp"))
                .unwrap()
                .next()
                .is_none()
        );
        std::fs::remove_dir_all(cache_dir).unwrap();
        assert!(
            finished,
            "downstream retained the cold fill beyond the fill deadline"
        );
    }

    /// HEAD leaves no downstream body consumer. Exercise a cold fill with a
    /// tiny budget, checking the lease and staging directory after completion.
    fn sec80_head_fill(tag: &str, body: &'static [u8], stall: bool) -> Option<Vec<u8>> {
        use std::time::Duration;

        let addr = "127.0.0.1:0".parse().unwrap();
        let (sent, received) = std::sync::mpsc::channel();
        let origin = crate::server::spawn(addr, move |_, mut stream| {
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
                .unwrap();
            stream.write_all(body).unwrap();
            let released = if stall {
                // Bound the old implementation too. With a deadline the proxy
                // must close the socket before this fallback EOF.
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                matches!(stream.read(&mut [0]), Ok(0))
            } else {
                true
            };
            sent.send(released).unwrap();
        })
        .unwrap();
        let cache_dir = std::env::temp_dir().join(format!(
            "proxy-fill-{tag}-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        std::fs::create_dir(&cache_dir).unwrap();
        let mut state = State::new(Config {
            cache_dir: cache_dir.clone(),
            upstream: format!("http://{}", origin.addr),
            ..Config::default()
        })
        .unwrap();
        let limits = Arc::get_mut(&mut state).unwrap();
        limits.nar_fill_bytes = 8;
        limits.nar_fill_timeout = Duration::from_millis(if stall { 200 } else { 5000 });
        let listener = std::net::TcpListener::bind(addr).unwrap();
        let _reader = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let request = Request {
            method: "HEAD".into(),
            target: "/nar/fixture.nar".into(),
            headers: vec![],
        };
        handle(&state, request, stream);
        let released = received.recv_timeout(Duration::from_secs(4)).unwrap();
        assert!(state.single_flight.inflight.lock().unwrap().is_empty());
        assert!(
            std::fs::read_dir(cache_dir.join(".tmp"))
                .unwrap()
                .next()
                .is_none()
        );
        let cached = std::fs::read(cache_dir.join("nar/fixture.nar")).ok();
        std::fs::remove_dir_all(cache_dir).unwrap();
        assert!(released, "proxy waited for the origin's fallback EOF");
        cached
    }

    #[test]
    fn security_sec80_close_delimited_nar_fill_stops_at_wire_byte_limit() {
        let exact = b"12345678";
        assert_eq!(
            sec80_head_fill("exact", exact, false).as_deref(),
            Some(exact.as_slice())
        );
        assert_eq!(sec80_head_fill("oversize", b"123456789", false), None);
    }

    #[test]
    fn security_sec80_stalled_nar_fill_must_not_commit_on_late_eof() {
        assert_eq!(sec80_head_fill("stalled", b"a", true), None);
    }

    #[test]
    fn security_sec46_held_leader_and_followers_leave_control_capacity() {
        use std::time::Duration;
        let addr = "127.0.0.1:0".parse().unwrap();
        let origin = crate::server::spawn(addr, |_, mut stream| {
            http::write_response(&mut stream, 200, "application/octet-stream", b"nar data")
                .unwrap();
        })
        .unwrap();
        let cache_dir = std::env::temp_dir().join(format!(
            "proxy-clear-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        std::fs::create_dir(&cache_dir).unwrap();
        let state = State::new(Config {
            cache_dir: cache_dir.clone(),
            upstream: format!("http://{}", origin.addr),
            ..Config::default()
        })
        .unwrap();
        state.set_faults(FaultConfig {
            hold_nar_at_bytes: Some(1),
            ..FaultConfig::default()
        });
        let proxy = state.clone();
        const LIMIT: usize = 4;
        let server = crate::server::spawn_limited(addr, LIMIT, move |req, stream| {
            handle(&proxy, req, stream)
        })
        .unwrap();
        let wait_until = |f: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if f() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            false
        };
        let mut clients = Vec::new();
        for n in 1..=LIMIT {
            let mut client = TcpStream::connect(server.addr).unwrap();
            client
                .write_all(b"GET /nar/x.nar HTTP/1.1\r\n\r\n")
                .unwrap();
            client.set_nonblocking(true).unwrap();
            clients.push(client);
            if n == 1 {
                assert!(wait_until(&|| state.held_at().is_some()));
            } else {
                // A follower either waits on the lease or is rejected for overload.
                assert!(wait_until(
                    &|| state.in_flight() >= n as u64 || clients[n - 1].peek(&mut [0]).is_ok()
                ));
            }
        }
        let cleared = wait_until(&|| {
            let mut control = TcpStream::connect(server.addr).unwrap();
            control
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut response = String::new();
            control
                .write_all(b"POST /__testproxy/faults/clear HTTP/1.1\r\n\r\n")
                .is_ok()
                && control.read_to_string(&mut response).is_ok()
                && response.starts_with("HTTP/1.1 200")
        });
        state.set_faults(FaultConfig::default());
        assert!(wait_until(&|| state.in_flight() == 0));
        std::fs::remove_dir_all(cache_dir).unwrap();
        assert!(
            cleared,
            "the only request able to release the held NAR was refused"
        );
    }

    #[test]
    fn security_sec33_unmatched_gap_keys_have_a_byte_budget() {
        let cache_dir = std::env::temp_dir().join(format!(
            "proxy-gap-budget-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        let state = State::new(Config {
            cache_dir: cache_dir.clone(),
            ..Config::default()
        })
        .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let _reader = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_write_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let request = Request {
            method: "HEAD".into(),
            target: "/x.narinfo".into(),
            headers: vec![],
        };
        // Each cached metadata object fits the individual upstream body limit.
        // No NAR requests follow, so all of these URLs are outstanding.
        let padding = "a".repeat(METADATA_BODY_LIMIT / 2);
        for i in 0..34 {
            std::fs::write(
                cache_dir.join("x.narinfo"),
                format!("URL: nar/{i}-{padding}.nar\n"),
            )
            .unwrap();
            let response = serve_metadata(
                &state,
                &request,
                Kind::Narinfo,
                &FaultConfig::default(),
                &mut stream,
            );
            assert_eq!(response.status, 200);
        }
        let gaps = state.gaps.lock().unwrap();
        assert!(gaps.dropped > 0);
        let bytes: usize = gaps.sent.keys().map(String::len).sum();
        let _ = std::fs::remove_dir_all(cache_dir);
        assert!(
            bytes <= 16 * 1024 * 1024,
            "retained {bytes} bytes of unmatched URLs"
        );
    }

    #[test]
    fn extracts_nar_url() {
        let narinfo = b"StorePath: /nix/store/x\nURL: nar/abc.nar\nNarHash: sha256:0\n";
        assert_eq!(
            nar_url_from_narinfo(narinfo),
            Some("nar/abc.nar".to_string())
        );
    }

    #[test]
    fn parse_faults_roundtrips_and_rejects_unknown() {
        let faults = parse_faults(
            "latency_nar_ms=50&http_error=503&http_error_kind=narinfo&truncate_pct=25",
        )
        .unwrap();
        assert_eq!(
            faults.latency_for(Kind::Nar),
            Some(std::time::Duration::from_millis(50))
        );
        assert_eq!(faults.http_error_for(Kind::Narinfo), Some(503));
        assert_eq!(faults.http_error_for(Kind::Nar), None);
        assert_eq!(faults.truncate_nar_pct, Some(25));
        assert!(parse_faults("bogus=1").is_err());
    }

    #[test]
    fn parse_faults_reads_throttle_and_rejects_garbage() {
        let faults = parse_faults("throttle_nar_bps=8388608").unwrap();
        assert_eq!(faults.throttle_nar_bps, Some(8 * 1024 * 1024));
        assert!(parse_faults("throttle_nar_bps=notanumber").is_err());
    }

    #[test]
    fn parse_faults_reads_hold_and_rejects_garbage() {
        let faults = parse_faults("hold_nar_at_bytes=65536").unwrap();
        assert_eq!(faults.hold_nar_at_bytes, Some(65536));
        assert!(parse_faults("hold_nar_at_bytes=-1").is_err());

        let faults = parse_faults("hold_narinfo=1").unwrap();
        assert!(faults.hold_narinfo);
        assert!(!parse_faults("hold_narinfo=0").unwrap().hold_narinfo);
    }

    #[test]
    fn a_metadata_body_short_of_its_declared_length_is_refused() {
        // BITE: the old read-to-end would hand back the 2 bytes and cache them
        // as a "complete" narinfo; now the mismatch is an error.
        let mut short = std::io::Cursor::new(b"he".to_vec());
        assert!(read_metadata_body(&mut short, Some(10)).is_err());
        // A body past the declared length is equally not the promised object.
        let mut long = std::io::Cursor::new(b"hello, world!!".to_vec());
        assert!(read_metadata_body(&mut long, Some(4)).is_err());
    }

    #[test]
    fn a_metadata_body_matching_its_declared_length_is_admitted() {
        let mut body = std::io::Cursor::new(b"StorePath: x\n".to_vec());
        assert_eq!(
            read_metadata_body(&mut body, Some(b"StorePath: x\n".len() as u64))
                .expect("an exact-length body is admitted"),
            b"StorePath: x\n".to_vec()
        );
        // And a close-delimited body with no declared length stays legitimate.
        let mut undeclared = std::io::Cursor::new(b"a".to_vec());
        assert_eq!(
            read_metadata_body(&mut undeclared, None).expect("EOF-delimited is fine"),
            b"a".to_vec()
        );
    }

    #[test]
    fn a_metadata_body_past_the_size_bound_is_refused() {
        // BITE: the old unbounded read would take the whole thing (and cache it);
        // the bound makes an over-limit body an error, never a truncated object.
        let mut huge = std::io::Cursor::new(vec![b'a'; METADATA_BODY_LIMIT + 1]);
        assert!(read_metadata_body(&mut huge, None).is_err());
    }
}
