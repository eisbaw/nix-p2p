//! Closure prefetch (TASK-336): make nix-p2p FASTER than fetching upstream directly.
//!
//! Nix resolves a closure one level at a time: it asks for a narinfo, reads its
//! `References:`, then asks for those, so a closure of depth D costs at least D serial
//! round trips to the substituter. The daemon sees every narinfo it serves, so it can
//! fetch the referenced narinfos in the background, through the SAME source chain (disk
//! cache -> upstream). A source that requires fresh authority can share concurrent
//! queries but cannot reuse a completed prefetch, so it skips speculative work.
//!
//! Bounds and honesty:
//!   * Paths that already exist in the local Nix store are skipped, with their whole
//!     subtree: Nix never asks a substituter for a valid path, so prefetching them would
//!     only add upstream load.
//!   * At most [`MAX_PREFETCH_TASKS`] prefetches exist at once (queued or running), of
//!     which at most [`PREFETCH_CONCURRENCY`] fetch; a reference arriving past that
//!     ceiling is skipped, never queued. At most [`MAX_SEEN`] hashes are remembered. A
//!     prefetch failure is silent and harmless: Nix's own request then takes the normal
//!     path.
//!   * Single-flight: a request for a hash whose prefetch is in flight receives that
//!     prefetch's response instead of fetching the same narinfo a second time. It waits
//!     at most its own remaining budget; whatever it waited is charged to that budget.
//!   * Prefetch tasks are detached `tokio::spawn`s; they only fill the cache and end when
//!     their fetch ends (each fetch is bounded by the inner source's own timeouts).
//!   * Prefetch only pays off when `inner` is a cache; the composition root wires it only
//!     then (see [`crate::run`]).
//!
//! The raw-serve decision ("will a peer serve this NAR raw?") is the other per-narinfo cost:
//! a DHT lookup on every response, cache hits included. [`MemoRawServe`] remembers each
//! decision for [`RAW_DECISION_TTL`] (a "no" for [`RAW_DECISION_NEGATIVE_TTL`]) and single-flights concurrent asks, and the prefetcher
//! warms it, so Nix's request is a disk-cache hit plus a memo hit.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http_body_util::BodyExt;
use tokio::sync::{Semaphore, watch};

use crate::rewrite::RawServeDecision;
use crate::source::{MAX_NARINFO_BYTES, NarinfoSource, SourceError, StoreHash, UpstreamResponse};

/// How many background narinfo prefetches may run at once.
pub const PREFETCH_CONCURRENCY: usize = 16;
/// Maximum concurrent tasks and cumulative speculative tasks per foreground request.
/// A narrow chain cannot keep replenishing the budget by finishing its parents.
pub const MAX_PREFETCH_TASKS: usize = 256;
/// How long a request with no budget waits for an in-flight prefetch of its hash. Only
/// guards against a prefetch that never ends; the inner source has its own timeouts.
pub const INFLIGHT_WAIT_WITHOUT_BUDGET: Duration = Duration::from_secs(30);
/// How many distinct store hashes the prefetcher remembers before it stops prefetching
/// new ones (the set is then cleared, so a long-running daemon keeps prefetching).
pub const MAX_SEEN: usize = 65_536;
/// How long a "yes" raw-serve decision is reused. A stale "yes" costs what a peer failure
/// costs today (the NAR falls back).
pub const RAW_DECISION_TTL: Duration = Duration::from_secs(30);
/// How long a "no" is reused: short, because a peer often announces a path moments after
/// the first ask (its LAN metadata lookup admits and announces it).
pub const RAW_DECISION_NEGATIVE_TTL: Duration = Duration::from_secs(2);

/// A [`NarinfoSource`] wrapper that prefetches each served narinfo's references.
pub struct PrefetchingNarinfoSource {
    state: Arc<State>,
}

struct State {
    inner: Arc<dyn NarinfoSource>,
    store_dir: PathBuf,
    /// Warmed for every prefetched narinfo, when set.
    raw_serve: Option<Arc<dyn RawServeDecision>>,
    /// Fetch permits ([`PREFETCH_CONCURRENCY`]).
    permits: Arc<Semaphore>,
    /// Task permits ([`MAX_PREFETCH_TASKS`]), taken before a task is spawned.
    tasks: Arc<Semaphore>,
    /// Hashes already prefetched or being prefetched (bounded by MAX_SEEN).
    seen: Mutex<HashSet<String>>,
    /// In-flight prefetches. The value becomes `Some` when a 200 or 404 is read; the
    /// sender is dropped without a value otherwise.
    inflight: Flights<Prefetched>,
}

type Flights<T> = Mutex<HashMap<String, watch::Receiver<Option<T>>>>;

/// Only the owner removes a registration. Dropping its future also wakes
/// waiters, including on client disconnect and errors collecting the body.
struct Flight<'a, T> {
    flights: &'a Flights<T>,
    key: &'a str,
    sender: watch::Sender<Option<T>>,
}

impl<'a, T> Flight<'a, T> {
    fn register(flights: &'a Flights<T>, key: &'a str) -> Result<Self, watch::Receiver<Option<T>>> {
        let mut map = flights.lock().expect("flight map poisoned");
        if let Some(waiter) = map.get(key) {
            return Err(waiter.clone());
        }
        let (sender, waiter) = watch::channel(None);
        map.insert(key.to_string(), waiter);
        Ok(Self {
            flights,
            key,
            sender,
        })
    }
}

impl<T> Drop for Flight<'_, T> {
    fn drop(&mut self) {
        self.flights
            .lock()
            .expect("flight map poisoned")
            .remove(self.key);
    }
}

/// A prefetched narinfo response, shared with requests that waited for it.
#[derive(Clone)]
struct Prefetched {
    status: u16,
    headers: http::HeaderMap,
    body: Bytes,
}

impl PrefetchingNarinfoSource {
    /// Wrap `inner` (normally the narinfo disk cache, so prefetched entries land in it).
    /// `store_dir` is the local Nix store (`/nix/store`), used to skip valid paths.
    pub fn new(inner: Arc<dyn NarinfoSource>, store_dir: impl Into<PathBuf>) -> Self {
        PrefetchingNarinfoSource {
            state: Arc::new(State {
                inner,
                store_dir: store_dir.into(),
                raw_serve: None,
                permits: Arc::new(Semaphore::new(PREFETCH_CONCURRENCY)),
                tasks: Arc::new(Semaphore::new(MAX_PREFETCH_TASKS)),
                seen: Mutex::new(HashSet::new()),
                inflight: Mutex::new(HashMap::new()),
            }),
        }
    }
}

impl PrefetchingNarinfoSource {
    /// Also warm `decision` for every prefetched narinfo (pass the daemon's [`MemoRawServe`]).
    pub fn with_raw_serve(self, decision: Arc<dyn RawServeDecision>) -> Self {
        let state = Arc::into_inner(self.state).expect("with_raw_serve before first use");
        PrefetchingNarinfoSource {
            state: Arc::new(State {
                raw_serve: Some(decision),
                ..state
            }),
        }
    }
}

#[cfg(test)]
thread_local! {
    static OWNED_REFS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SEEN_LOCKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn owned_reference(hash: &str, name: &str) -> (String, String) {
    #[cfg(test)]
    OWNED_REFS.set(OWNED_REFS.get() + 1);
    (hash.to_string(), name.to_string())
}

/// The `References:` of a narinfo as `(store hash, full store path name)` pairs, minus the
/// narinfo's own path (a self-reference). Malformed entries are skipped.
pub fn references(narinfo: &[u8]) -> Vec<(String, String)> {
    borrowed_references(narinfo)
        .map(|(hash, name)| owned_reference(hash, name))
        .collect()
}

fn borrowed_references(narinfo: &[u8]) -> impl Iterator<Item = (&str, &str)> {
    let text = std::str::from_utf8(narinfo).unwrap_or_default();
    let own = text
        .lines()
        .find_map(|l| l.strip_prefix("StorePath: "))
        .and_then(|p| p.trim().rsplit('/').next())
        .and_then(|name| name.get(..32))
        .unwrap_or("");
    text.lines()
        .filter_map(|l| l.strip_prefix("References:"))
        .flat_map(str::split_whitespace)
        .filter_map(move |name| {
            let hash = name.get(..32)?;
            let valid = !name.contains('/')
                && name.len() > 33
                && name.as_bytes().get(32) == Some(&b'-')
                && crate::nixbase32::is_valid_store_hash_bytes(hash.as_bytes());
            (valid && hash != own).then_some((hash, name))
        })
}

// Keep the first name per hash in input order. The set borrows the bounded
// narinfo and grows only as far as the scheduler actually reads.
fn prefetch_candidates(narinfo: &[u8]) -> impl Iterator<Item = (&str, &str)> {
    let mut distinct = HashSet::new();
    borrowed_references(narinfo).filter(move |&(hash, _)| distinct.insert(hash))
}

/// Only warm from cacheable, unambiguous metadata for the requested path.
/// This is a structural gate, not signature verification.
fn warmable(
    hash: &str,
    headers: &http::HeaderMap,
    body: &[u8],
) -> Option<crate::catalog::Correlation> {
    if crate::source::headers_must_fail_closed(headers)
        || !crate::narinfo_cache::is_well_formed_narinfo(body)
        || !crate::nixbase32::is_valid_store_hash_bytes(hash.as_bytes())
    {
        return None;
    }
    let c = crate::catalog::parse_correlation(body)?;
    let path = c.store_path.as_deref()?.strip_prefix("/nix/store/")?;
    let (own, name) = path.split_once('-')?;
    (own == hash && !name.is_empty() && !name.contains('/')).then_some(c)
}

fn remember(seen: &mut HashSet<String>, hash: &str) {
    if seen.len() >= MAX_SEEN && !seen.contains(hash) {
        seen.clear();
    }
    seen.insert(hash.to_owned());
}

impl State {
    /// Start background prefetches for the references of `narinfo`, as far as the task
    /// ceiling allows.
    fn prefetch_references(self: &Arc<Self>, narinfo: &[u8], budget: &Arc<Semaphore>) {
        for (hash, name) in prefetch_candidates(narinfo) {
            let task = {
                let mut seen = self.seen.lock().expect("prefetch seen poisoned");
                #[cfg(test)]
                SEEN_LOCKS.set(SEEN_LOCKS.get() + 1);
                if seen.contains(hash) {
                    continue;
                }
                // Past the ceiling the reference is skipped, not queued.
                let Ok(task) = Arc::clone(&self.tasks).try_acquire_owned() else {
                    return;
                };
                let Ok(cost) = budget.try_acquire() else {
                    return;
                };
                cost.forget();
                remember(&mut seen, hash);
                task
            };
            let (hash, name) = owned_reference(hash, name);
            let state = Arc::clone(self);
            let remaining = Arc::clone(budget);
            tokio::spawn(async move {
                state.prefetch_one(&hash, &name, &remaining).await;
                drop(task);
            });
        }
    }

    async fn prefetch_one(self: &Arc<Self>, hash: &str, name: &str, budget: &Arc<Semaphore>) {
        // A path already valid locally is never requested by Nix: skip it and its subtree.
        let path = self.store_dir.join(name);
        if tokio::task::spawn_blocking(move || crate::StorePath::path_exists(&path))
            .await
            .unwrap_or(false)
        {
            return;
        }
        let Ok(_permit) = Arc::clone(&self.permits).acquire_owned().await else {
            return;
        };
        // Reuse a fetch already in flight for this hash (a foreground request, most
        // often): fetching it again would double the upstream's narinfo load while Nix
        // is actively fetching the same closure. `fetch_shared` registers our own fetch
        // only when none is in flight, so a Nix request never waits behind a prefetch
        // that is still queued for a permit.
        let prefetched = self.fetch_shared(hash).await;
        drop(_permit);
        let Some(Prefetched {
            status: 200,
            body,
            headers,
        }) = prefetched
        else {
            return;
        };
        let Some(c) = warmable(hash, &headers, &body) else {
            return;
        };
        self.prefetch_references(&body, budget);
        if let Some(decision) = &self.raw_serve {
            crate::stats_body::observe_upstream_narinfo(&c, &body);
            decision
                .will_serve_raw_sized(c.nar_hash.as_str(), c.nar_size)
                .await;
        }
    }

    /// Fetch and read `hash`'s narinfo; `None` when the fetch or the read fails.
    async fn fetch_prefetched(&self, hash: &str) -> Option<Prefetched> {
        let response = self.inner.fetch(&StoreHash::new(hash)).await.ok()?;
        let body = http_body_util::Limited::new(response.body, MAX_NARINFO_BYTES)
            .collect()
            .await
            .ok()?
            .to_bytes();
        Some(Prefetched {
            status: response.status,
            headers: response.headers,
            body,
        })
    }

    /// Fetch `hash`'s narinfo, sharing any concurrent fetch of the same hash: an answer
    /// in flight (either direction) is waited for and reused; otherwise this fetch
    /// registers itself so concurrent asks share ITS result.
    async fn fetch_shared(&self, hash: &str) -> Option<Prefetched> {
        let done = match Flight::register(&self.inflight, hash) {
            Ok(owner) => owner,
            Err(waiter) => return wait_for_answer(waiter, INFLIGHT_WAIT_WITHOUT_BUDGET).await,
        };
        let prefetched = self.fetch_prefetched(hash).await;
        // Only a definitive answer is shared; on anything else a waiter fetches itself.
        if let Some(p) = prefetched
            .as_ref()
            .filter(|p| matches!(p.status, 200 | 404))
        {
            done.sender.send_replace(Some(p.clone()));
        }
        prefetched
    }
}

async fn wait_for_answer<T: Clone>(
    mut waiter: watch::Receiver<Option<T>>,
    wait: Duration,
) -> Option<T> {
    tokio::time::timeout(wait, waiter.wait_for(Option::is_some))
        .await
        .ok()?
        .ok()?
        .clone()
}

#[async_trait]
impl NarinfoSource for PrefetchingNarinfoSource {
    fn requires_fresh_authority(&self) -> bool {
        self.state.inner.requires_fresh_authority()
    }

    fn lan_classifier(self: std::sync::Arc<Self>) -> Option<crate::source::LanClassifier> {
        self.state.inner.clone().lan_classifier()
    }

    async fn fetch(&self, store_hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
        self.fetch_within(store_hash, None).await
    }

    async fn fetch_within(
        &self,
        store_hash: &StoreHash,
        budget: Option<Duration>,
    ) -> Result<UpstreamResponse, SourceError> {
        let started = std::time::Instant::now();
        let wait = budget.unwrap_or(INFLIGHT_WAIT_WITHOUT_BUDGET);
        let mut registered = None;
        let key = store_hash.as_str();
        let shared = match Flight::register(&self.state.inflight, key) {
            Ok(owner) => {
                registered = Some(owner);
                None
            }
            Err(waiter) => wait_for_answer(waiter, wait).await,
        };
        let response = match shared {
            Some(p) => UpstreamResponse {
                status: p.status,
                headers: p.headers,
                body: crate::body::full(p.body),
                source: None,
            },
            None => {
                let remaining = budget.map(|b| b.saturating_sub(started.elapsed()));
                self.state.inner.fetch_within(store_hash, remaining).await?
            }
        };
        // A delegated miss describes current LAN holdings and bypasses the
        // negative cache. Publish it to this flight's waiters only. Dropping
        // the owner removes the flight before any subsequent request.
        let share_delegated = registered.is_some()
            && response.status == 404
            && response
                .headers
                .contains_key(crate::narinfo_cache::DELEGATED_404);
        if response.status != 200 && !share_delegated {
            return Ok(response);
        }
        let status = response.status;
        let headers = response.headers.clone();
        let body = response.body;
        let bytes: Bytes = http_body_util::Limited::new(body, MAX_NARINFO_BYTES)
            .collect()
            .await
            .map_err(|e| {
                SourceError::Upstream(format!(
                    "reading narinfo body (or exceeds {MAX_NARINFO_BYTES} B): {e}"
                ))
            })?
            .to_bytes();
        if let Some(owner) = registered {
            owner.sender.send_replace(Some(Prefetched {
                status,
                headers: headers.clone(),
                body: bytes.clone(),
            }));
        }
        if status == 200
            && !self.requires_fresh_authority()
            && warmable(key, &headers, &bytes).is_some()
        {
            remember(
                &mut self.state.seen.lock().expect("prefetch seen poisoned"),
                key,
            );
            self.state
                .prefetch_references(&bytes, &Arc::new(Semaphore::new(MAX_PREFETCH_TASKS)));
        }
        Ok(UpstreamResponse {
            status,
            headers,
            body: crate::body::full(bytes),
            source: None,
        })
    }
}

/// Remembers [`RawServeDecision`] answers for [`RAW_DECISION_TTL`] and single-flights
/// concurrent asks for the same NarHash (see the module doc).
pub struct MemoRawServe {
    inner: Arc<dyn RawServeDecision>,
    memo: Mutex<HashMap<String, (bool, std::time::Instant)>>,
    inflight: Flights<bool>,
}

impl MemoRawServe {
    pub fn new(inner: Arc<dyn RawServeDecision>) -> Self {
        MemoRawServe {
            inner,
            memo: Mutex::new(HashMap::new()),
            inflight: Mutex::new(HashMap::new()),
        }
    }

    fn fresh(&self, nar_hash: &str) -> Option<bool> {
        let memo = self.memo.lock().expect("raw memo poisoned");
        memo.get(nar_hash)
            .filter(|(v, at)| {
                at.elapsed()
                    < if *v {
                        RAW_DECISION_TTL
                    } else {
                        RAW_DECISION_NEGATIVE_TTL
                    }
            })
            .map(|(v, _)| *v)
    }
}

#[async_trait]
impl RawServeDecision for MemoRawServe {
    async fn will_serve_raw(&self, nar_hash: &str) -> bool {
        self.will_serve_raw_sized(nar_hash, 0).await
    }

    async fn will_serve_raw_sized(&self, nar_hash: &str, nar_size: u64) -> bool {
        if let Some(v) = self.fresh(nar_hash) {
            return v;
        }
        let owner = match Flight::register(&self.inflight, nar_hash) {
            Ok(owner) => owner,
            Err(waiter) => {
                let answer = wait_for_answer(waiter, Duration::from_secs(30)).await;
                return match answer {
                    Some(v) => v,
                    // The deciding task ended without an answer (or took too long): decide here.
                    None => self.inner.will_serve_raw_sized(nar_hash, nar_size).await,
                };
            }
        };
        let v = self.inner.will_serve_raw_sized(nar_hash, nar_size).await;
        {
            let mut memo = self.memo.lock().expect("raw memo poisoned");
            if memo.len() >= MAX_SEEN {
                memo.clear();
            }
            memo.insert(nar_hash.to_string(), (v, std::time::Instant::now()));
        }
        owner.sender.send_replace(Some(v));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccc";

    fn narinfo(hash: &str, refs: &[&str]) -> Vec<u8> {
        let refs: Vec<String> = refs.iter().map(|h| format!("{h}-pkg")).collect();
        format!(
            "StorePath: /nix/store/{hash}-pkg\nURL: nar/x.nar\nCompression: none\n\
             NarHash: sha256:x\nNarSize: 1\nReferences: {hash}-pkg {}\nSig: fixture:abc\n",
            refs.join(" ")
        )
        .into_bytes()
    }

    /// A source that serves a fixed DAG and counts fetches per hash.
    struct Dag {
        graph: HashMap<&'static str, Vec<&'static str>>,
        fetches: Mutex<HashMap<String, usize>>,
        total: AtomicUsize,
    }

    #[async_trait]
    impl NarinfoSource for Dag {
        async fn fetch(&self, h: &StoreHash) -> Result<UpstreamResponse, SourceError> {
            self.total.fetch_add(1, Ordering::Relaxed);
            *self
                .fetches
                .lock()
                .unwrap()
                .entry(h.as_str().to_string())
                .or_default() += 1;
            tokio::time::sleep(Duration::from_millis(20)).await;
            let Some(refs) = self.graph.get(h.as_str()) else {
                return Ok(UpstreamResponse {
                    status: 404,
                    headers: http::HeaderMap::new(),
                    body: crate::body::empty(),
                    source: None,
                });
            };
            Ok(UpstreamResponse {
                status: 200,
                headers: http::HeaderMap::new(),
                body: crate::body::full(narinfo(h.as_str(), refs).into()),
                source: None,
            })
        }
    }

    fn dag() -> Arc<Dag> {
        Arc::new(Dag {
            graph: HashMap::from([(A, vec![B]), (B, vec![C]), (C, vec![])]),
            fetches: Mutex::new(HashMap::new()),
            total: AtomicUsize::new(0),
        })
    }

    #[tokio::test]
    async fn fresh_authority_shares_concurrent_queries_without_speculative_fetches() {
        struct Fresh(Arc<Dag>);
        #[async_trait]
        impl NarinfoSource for Fresh {
            fn requires_fresh_authority(&self) -> bool {
                true
            }
            async fn fetch(&self, h: &StoreHash) -> Result<UpstreamResponse, SourceError> {
                self.0.fetch(h).await
            }
        }
        let origin = dag();
        let source = PrefetchingNarinfoSource::new(Arc::new(Fresh(origin.clone())), "/nix/store");
        let key = StoreHash::new(A);
        let (first, second) = tokio::join!(source.fetch(&key), source.fetch(&key));
        assert_eq!(first.unwrap().status, 200);
        assert_eq!(second.unwrap().status, 200);
        assert_eq!(origin.total.load(Ordering::Relaxed), 1);
        assert!(source.state.seen.lock().unwrap().is_empty());
        assert_eq!(source.fetch(&key).await.unwrap().status, 200);
        assert_eq!(origin.total.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn references_skip_self_and_malformed_entries() {
        let mut bytes = narinfo(A, &[B, C]);
        bytes.extend_from_slice(b"References: short-name\n");
        assert_eq!(
            references(&bytes),
            vec![
                (B.into(), format!("{B}-pkg")),
                (C.into(), format!("{C}-pkg"))
            ]
        );
    }

    /// The whole closure is fetched after ONE request, so Nix's later requests are cache
    /// hits; each hash is fetched exactly once even when Nix asks while it is in flight.
    #[tokio::test]
    async fn prefetches_the_closure_once_and_single_flights_requests() {
        let inner = dag();
        let empty_store = tempfile_dir();
        let source = PrefetchingNarinfoSource::new(inner.clone(), &empty_store);
        assert_eq!(source.fetch(&StoreHash::new(A)).await.unwrap().status, 200);
        wait_until(|| inner.fetches.lock().unwrap().contains_key(B)).await;
        // B is being prefetched now; Nix's request for it receives that response.
        let response = source.fetch(&StoreHash::new(B)).await.unwrap();
        assert_eq!(response.status, 200);
        let body = response.body.collect().await.unwrap().to_bytes();
        assert_eq!(body, narinfo(B, &[C]));
        wait_until(|| inner.fetches.lock().unwrap().contains_key(C)).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let fetches = inner.fetches.lock().unwrap().clone();
        assert_eq!(fetches.get(C), Some(&1), "C prefetched once: {fetches:?}");
        assert_eq!(fetches.get(B), Some(&1), "B fetched once: {fetches:?}");
    }

    #[tokio::test]
    async fn perf10_foreground_delegated_miss_is_shared_only_while_in_flight() {
        use crate::narinfo_cache::DELEGATED_404;
        use std::task::{Context, Waker};

        struct Delegated {
            calls: AtomicUsize,
            gate: Semaphore,
        }
        #[async_trait]
        impl NarinfoSource for Delegated {
            async fn fetch(&self, _: &StoreHash) -> Result<UpstreamResponse, SourceError> {
                self.calls.fetch_add(1, Ordering::Relaxed);
                let _permit = self.gate.acquire().await.unwrap();
                let mut headers = http::HeaderMap::new();
                headers.insert(DELEGATED_404, http::HeaderValue::from_static("1"));
                Ok(UpstreamResponse {
                    status: 404,
                    headers,
                    body: crate::body::full(Bytes::from_static(b"missing")),
                    source: None,
                })
            }
        }
        let inner = Arc::new(Delegated {
            calls: AtomicUsize::new(0),
            gate: Semaphore::new(0),
        });
        let source = PrefetchingNarinfoSource::new(inner.clone(), tempfile_dir());
        let hash = StoreHash::new(A);
        let mut requests: Vec<_> = (0..32).map(|_| source.fetch(&hash)).collect();
        // Force every waiter to register before finishing the owner.
        for request in &mut requests {
            assert!(
                request
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_pending()
            );
        }
        assert_eq!(inner.calls.load(Ordering::Relaxed), 1);
        inner.gate.add_permits(1);
        for request in requests {
            let response = request.await.unwrap();
            assert_eq!(response.status, 404);
            assert_eq!(response.headers[DELEGATED_404], "1");
            assert_eq!(
                response.body.collect().await.unwrap().to_bytes(),
                &b"missing"[..]
            );
        }
        assert_eq!(inner.calls.load(Ordering::Relaxed), 1);
        // Current holdings can change immediately after the shared answer.
        assert_eq!(source.fetch(&hash).await.unwrap().status, 404);
        assert_eq!(inner.calls.load(Ordering::Relaxed), 2);
    }

    /// A foreground fetch in flight for a hash a prefetch then wants must be REUSED, not
    /// fetched again: the upstream narinfo load while Nix actively fetches a closure
    /// stays at one fetch per hash. (The reverse sharing - a foreground request waiting
    /// on an in-flight prefetch - is pinned by the closure test above.)
    #[tokio::test]
    async fn a_prefetch_reuses_a_foreground_fetch_of_the_same_hash() {
        // `Gated`: B's first fetch blocks until a semaphore permit is added; every fetch
        // is counted.
        struct Gated {
            gate: tokio::sync::Semaphore,
            fetches: Mutex<Vec<String>>,
        }
        #[async_trait]
        impl NarinfoSource for Gated {
            async fn fetch(&self, h: &StoreHash) -> Result<UpstreamResponse, SourceError> {
                self.fetches.lock().unwrap().push(h.as_str().to_string());
                if h.as_str() == B {
                    let _ = self.gate.acquire().await;
                }
                Ok(UpstreamResponse {
                    status: 200,
                    headers: http::HeaderMap::new(),
                    body: crate::body::full(Bytes::from(narinfo(B, &[C]))),
                    source: None,
                })
            }
        }
        let inner = Arc::new(Gated {
            gate: tokio::sync::Semaphore::new(0),
            fetches: Mutex::new(Vec::new()),
        });
        let empty_store = tempfile_dir();
        let source = Arc::new(PrefetchingNarinfoSource::new(inner.clone(), &empty_store));
        // Nix's foreground fetch of B, held in flight.
        let fg = {
            let source = Arc::clone(&source);
            tokio::spawn(async move { source.fetch(&StoreHash::new(B)).await })
        };
        wait_until(|| !inner.fetches.lock().unwrap().is_empty()).await;
        // A prefetch of the same B, started while the foreground fetch is in flight.
        let state = Arc::clone(&source.state);
        tokio::spawn(async move {
            state
                .prefetch_one(B, "b", &Arc::new(Semaphore::new(MAX_PREFETCH_TASKS)))
                .await
        });
        // Long enough for a wrong second fetch to have happened; then release.
        tokio::time::sleep(Duration::from_millis(150)).await;
        inner.gate.add_permits(1);
        fg.await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let fetches = inner.fetches.lock().unwrap().clone();
        assert_eq!(
            fetches.iter().filter(|h| *h == B).count(),
            1,
            "B fetched once: {fetches:?}"
        );
    }

    /// Serves `root` with `refs`; any other hash hangs on its first fetch (a prefetch that
    /// never ends) and is a 404 afterwards. Records every fetch with its budget.
    struct HangingRefs {
        root: String,
        refs: Vec<String>,
        calls: Mutex<Vec<(String, Option<Duration>)>>,
    }

    impl HangingRefs {
        fn new(root: &str, refs: Vec<String>) -> Arc<Self> {
            Arc::new(HangingRefs {
                root: root.to_string(),
                refs,
                calls: Mutex::new(Vec::new()),
            })
        }

        fn calls(&self, hash: &str) -> Vec<Option<Duration>> {
            let calls = self.calls.lock().unwrap();
            calls
                .iter()
                .filter(|(h, _)| h == hash)
                .map(|(_, b)| *b)
                .collect()
        }
    }

    #[async_trait]
    impl NarinfoSource for HangingRefs {
        async fn fetch(&self, h: &StoreHash) -> Result<UpstreamResponse, SourceError> {
            self.fetch_within(h, None).await
        }

        async fn fetch_within(
            &self,
            h: &StoreHash,
            budget: Option<Duration>,
        ) -> Result<UpstreamResponse, SourceError> {
            let first = {
                let mut calls = self.calls.lock().unwrap();
                let first = !calls.iter().any(|(c, _)| c == h.as_str());
                calls.push((h.as_str().to_string(), budget));
                first
            };
            if h.as_str() == self.root {
                let refs: Vec<&str> = self.refs.iter().map(String::as_str).collect();
                return Ok(UpstreamResponse {
                    status: 200,
                    headers: http::HeaderMap::new(),
                    body: crate::body::full(narinfo(&self.root, &refs).into()),
                    source: None,
                });
            }
            if first {
                std::future::pending::<()>().await;
            }
            Ok(UpstreamResponse {
                status: 404,
                headers: http::HeaderMap::new(),
                body: crate::body::empty(),
                source: None,
            })
        }
    }

    /// A distinct valid store hash for each `i`.
    fn store_hash(mut i: usize) -> String {
        const ALPHABET: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";
        let mut hash = [b'0'; 32];
        for digit in hash.iter_mut().rev() {
            *digit = ALPHABET[i % 32];
            i /= 32;
        }
        String::from_utf8(hash.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn security_sec29_cancelled_owners_release_all_flights() {
        let inner = HangingRefs::new(A, vec![]);
        let source = PrefetchingNarinfoSource::new(inner.clone(), tempfile_dir());
        let memo = MemoRawServe::new(Arc::new(CountingDecision(AtomicUsize::new(0))));
        // Poll each owner once until blocked, then drop the future like a
        // disconnected HTTP client. No timer or scheduling race is needed.
        let key = StoreHash::new(B);
        tokio::select! {
            biased;
            _ = source.fetch(&key) => panic!("foreground did not block"),
            () = async { assert!(source.state.inflight.lock().unwrap().contains_key(B)); } => (),
        }
        tokio::select! {
            biased;
            _ = source.state.fetch_shared(C) => panic!("background did not block"),
            () = async { assert!(source.state.inflight.lock().unwrap().contains_key(C)); } => (),
        }
        tokio::select! {
            biased;
            _ = memo.will_serve_raw("sha256:x") => panic!("decision did not block"),
            () = async { assert!(memo.inflight.lock().unwrap().contains_key("sha256:x")); } => (),
        }
        assert_eq!(
            (
                source.state.inflight.lock().unwrap().len(),
                memo.inflight.lock().unwrap().len()
            ),
            (0, 0)
        );
    }

    #[tokio::test]
    async fn security_sec30_leaf_requests_respect_seen_limit() {
        let source = PrefetchingNarinfoSource::new(HangingRefs::new(A, vec![]), tempfile_dir());
        source
            .state
            .seen
            .lock()
            .unwrap()
            .extend((0..MAX_SEEN).map(store_hash));
        assert_eq!(source.fetch(&StoreHash::new(A)).await.unwrap().status, 200);
        let seen = source.state.seen.lock().unwrap();
        assert!(seen.contains(A));
        assert!(seen.len() <= MAX_SEEN);
    }

    /// One child per answer never saturates concurrent admission. Bound
    /// cumulative work even if each answer introduces a new, unseen hash.
    #[tokio::test]
    async fn security_sec31_one_root_has_a_finite_prefetch_budget() {
        struct Chain {
            requests: AtomicUsize,
            malformed: bool,
        }
        #[async_trait]
        impl NarinfoSource for Chain {
            async fn fetch(&self, h: &StoreHash) -> Result<UpstreamResponse, SourceError> {
                let i = self.requests.fetch_add(1, Ordering::Relaxed);
                let next = store_hash(i + 1);
                let mut body = if self.malformed {
                    format!("References: {next}-pkg\n").into_bytes()
                } else {
                    narinfo(h.as_str(), &[&next])
                };
                if i > MAX_PREFETCH_TASKS {
                    body.clear();
                }
                Ok(UpstreamResponse {
                    status: 200,
                    headers: http::HeaderMap::new(),
                    body: crate::body::full(body.into()),
                    source: None,
                })
            }
        }
        let mut counts = Vec::new();
        for malformed in [false, true] {
            let chain = Arc::new(Chain {
                requests: AtomicUsize::new(0),
                malformed,
            });
            let source = PrefetchingNarinfoSource::new(chain.clone(), tempfile_dir());
            source.fetch(&StoreHash::new(store_hash(0))).await.unwrap();
            // A parent spawns its child before releasing its task permit.
            tokio::time::timeout(Duration::from_secs(10), async {
                while source.state.tasks.available_permits() != MAX_PREFETCH_TASKS {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap();
            counts.push(chain.requests.load(Ordering::Relaxed));
        }
        assert!(
            (2..=1 + MAX_PREFETCH_TASKS).contains(&counts[0]) && counts[1] == 1,
            "request counts for a chain and malformed root: {counts:?}"
        );
    }

    #[tokio::test]
    async fn security_sec31_prefetch_cycle_stops_at_each_possible_back_edge() {
        for back_edge in [A, B, C] {
            let mut inner = dag();
            Arc::get_mut(&mut inner)
                .unwrap()
                .graph
                .insert(C, vec![back_edge]);
            let store = tempfile_dir();
            let source = PrefetchingNarinfoSource::new(inner.clone(), &store);
            assert_eq!(source.fetch(&StoreHash::new(A)).await.unwrap().status, 200);
            // A parent acquires its child's slot before returning its own.
            // Once all slots return, there can be no deferred next iteration.
            tokio::time::timeout(Duration::from_secs(10), async {
                while source.state.tasks.available_permits() != MAX_PREFETCH_TASKS {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap();
            std::fs::remove_dir(store).unwrap();
            let counts = inner.fetches.lock().unwrap();
            for hash in [A, B, C] {
                assert_eq!(
                    counts.get(hash),
                    Some(&1),
                    "back edge to {back_edge}: {counts:?}"
                );
            }
        }
    }

    #[test]
    fn prop_perf32_prefetch_keeps_first_name_in_wire_order() {
        use proptest::prelude::*;
        crate::prop_support::runner()
            .run(&prop::collection::vec(0usize..16, 0..96), |ids| {
                let mut bytes = narinfo(A, &[]);
                let mut all = Vec::new();
                let mut first = Vec::new();
                for (i, id) in ids.iter().enumerate() {
                    let hash = store_hash(*id);
                    let name = format!("{hash}-item-{i}");
                    bytes.extend_from_slice(format!("References: {name}\n").as_bytes());
                    if !ids[..i].contains(id) {
                        first.push((hash.clone(), name.clone()));
                    }
                    all.push((hash, name));
                }
                prop_assert_eq!(references(&bytes), all);
                let selected: Vec<_> = prefetch_candidates(&bytes)
                    .map(|(hash, name)| (hash.to_owned(), name.to_owned()))
                    .collect();
                prop_assert_eq!(selected, first);
                Ok(())
            })
            .unwrap();
    }

    #[tokio::test]
    async fn perf32_duplicate_references_bound_owned_entries_and_seen_locks() {
        let mut work = Vec::new();
        for copies in [32, 4096] {
            let mut refs = vec![B.to_owned(); copies];
            refs.push(C.to_owned());
            let inner = HangingRefs::new(A, refs);
            let source = PrefetchingNarinfoSource::new(inner.clone(), tempfile_dir());
            // Count synchronous work in the foreground on both a cold and
            // repeated answer. The background tasks never return metadata.
            for _ in 0..2 {
                OWNED_REFS.set(0);
                SEEN_LOCKS.set(0);
                assert_eq!(source.fetch(&StoreHash::new(A)).await.unwrap().status, 200);
                work.push((OWNED_REFS.get(), SEEN_LOCKS.get()));
            }
            wait_until(|| !inner.calls(C).is_empty() && !inner.calls(B).is_empty()).await;
            assert_eq!(inner.calls(B).len(), 1);
            assert_eq!(inner.calls(C).len(), 1);
        }
        assert!(
            work.iter().all(|&(owned, locks)| owned <= 2 && locks <= 2),
            "two unique references incurred (owned pairs, seen locks): {work:?}"
        );
    }

    /// A wide narinfo, served again and again, never has more than the ceiling of
    /// prefetch tasks alive, and the fetching ones are capped at the concurrency.
    #[tokio::test]
    async fn wide_and_repeated_narinfos_stay_under_the_task_ceiling() {
        let refs: Vec<String> = (1..=10_000).map(store_hash).collect();
        let inner = HangingRefs::new(&store_hash(0), refs);
        let source = PrefetchingNarinfoSource::new(inner.clone(), tempfile_dir());
        for _ in 0..3 {
            let response = source.fetch(&StoreHash::new(store_hash(0))).await.unwrap();
            assert_eq!(response.status, 200);
            tokio::time::sleep(Duration::from_millis(50)).await;
            let alive = tokio::runtime::Handle::current()
                .metrics()
                .num_alive_tasks();
            assert!(alive <= MAX_PREFETCH_TASKS, "{alive} prefetch tasks alive");
        }
        let fetching = inner.calls.lock().unwrap().len() - 3;
        assert_eq!(fetching, PREFETCH_CONCURRENCY);
    }

    /// A request that waits on a prefetch that does not finish gives up at its own budget
    /// and fetches with what is left of it.
    #[tokio::test]
    async fn waiting_on_a_prefetch_is_charged_to_the_request_budget() {
        let inner = HangingRefs::new(A, vec![B.to_string()]);
        let source = PrefetchingNarinfoSource::new(inner.clone(), tempfile_dir());
        source.fetch(&StoreHash::new(A)).await.unwrap();
        wait_until(|| !inner.calls(B).is_empty()).await;
        let started = std::time::Instant::now();
        let response = source
            .fetch_within(&StoreHash::new(B), Some(Duration::from_millis(100)))
            .await
            .unwrap();
        assert_eq!(response.status, 404);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(inner.calls(B), vec![None, Some(Duration::ZERO)]);
    }

    async fn wait_until(condition: impl Fn() -> bool) {
        for _ in 0..500 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("condition not reached");
    }

    /// A reference that is already a valid local path is not prefetched, nor its subtree.
    #[tokio::test]
    async fn skips_paths_already_in_the_local_store() {
        let inner = dag();
        let store = tempfile_dir();
        std::fs::create_dir_all(store.join(format!("{B}-pkg"))).unwrap();
        let source = PrefetchingNarinfoSource::new(inner.clone(), &store);
        source.fetch(&StoreHash::new(A)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let fetches = inner.fetches.lock().unwrap().clone();
        assert_eq!(fetches.get(B), None, "{fetches:?}");
        assert_eq!(fetches.get(C), None, "{fetches:?}");
    }

    struct CountingDecision(AtomicUsize);
    #[async_trait]
    impl RawServeDecision for CountingDecision {
        async fn will_serve_raw(&self, _: &str) -> bool {
            self.0.fetch_add(1, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(30)).await;
            true
        }
    }

    /// Concurrent asks for one NarHash cost one inner lookup, and a repeat is a memo hit.
    #[tokio::test]
    async fn memo_single_flights_and_reuses_decisions() {
        let inner = Arc::new(CountingDecision(AtomicUsize::new(0)));
        let memo = Arc::new(MemoRawServe::new(inner.clone()));
        let asks: Vec<_> = (0..8)
            .map(|_| {
                let memo = memo.clone();
                tokio::spawn(async move { memo.will_serve_raw("sha256:x").await })
            })
            .collect();
        for ask in asks {
            assert!(ask.await.unwrap());
        }
        assert!(memo.will_serve_raw("sha256:x").await);
        assert_eq!(inner.0.load(Ordering::Relaxed), 1);
        assert!(memo.will_serve_raw("sha256:y").await);
        assert_eq!(inner.0.load(Ordering::Relaxed), 2);
    }

    fn tempfile_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "nix-p2p-prefetch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
