//! Closure prefetch (TASK-336): make nix-p2p FASTER than fetching upstream directly.
//!
//! Nix resolves a closure one level at a time: it asks for a narinfo, reads its
//! `References:`, then asks for those, so a closure of depth D costs at least D serial
//! round trips to the substituter. The daemon sees every narinfo it serves, so it can
//! fetch the referenced narinfos in the background, through the SAME source chain (disk
//! cache -> LAN metadata race -> upstream). When Nix asks for the next level, the answer is
//! already in the disk cache.
//!
//! Bounds and honesty:
//!   * Paths that already exist in the local Nix store are skipped, with their whole
//!     subtree: Nix never asks a substituter for a valid path, so prefetching them would
//!     only add upstream load.
//!   * At most [`PREFETCH_CONCURRENCY`] prefetches run at once and at most
//!     [`MAX_SEEN`] hashes are remembered; past that, prefetch is skipped (never queued
//!     without bound). A prefetch failure is silent and harmless: Nix's own request then
//!     takes the normal path.
//!   * Single-flight: a request for a hash whose prefetch is in flight waits for it and
//!     then reads the cache, instead of fetching the same narinfo a second time.
//!   * Prefetch tasks are detached `tokio::spawn`s; they only fill the cache and end when
//!     their fetch ends (each fetch is bounded by the inner source's own timeouts).
//!
//! The raw-serve decision ("will a peer serve this NAR raw?") is the other per-narinfo cost:
//! a DHT lookup on every response, cache hits included. [`MemoRawServe`] remembers each
//! decision for [`RAW_DECISION_TTL`] (a "no" for [`RAW_DECISION_NEGATIVE_TTL`]) and single-flights concurrent asks, and the prefetcher
//! warms it, so Nix's request is a disk-cache hit plus a memo hit.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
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
    permits: Arc<Semaphore>,
    /// Hashes already prefetched or being prefetched (bounded by MAX_SEEN).
    seen: Mutex<HashSet<String>>,
    /// In-flight prefetches; the receiver errors when the prefetch task ends.
    inflight: Mutex<HashMap<String, watch::Receiver<()>>>,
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

/// The `References:` of a narinfo as `(store hash, full store path name)` pairs, minus the
/// narinfo's own path (a self-reference). Malformed entries are skipped.
pub fn references(narinfo: &[u8]) -> Vec<(String, String)> {
    let Ok(text) = std::str::from_utf8(narinfo) else {
        return Vec::new();
    };
    let own = text
        .lines()
        .find_map(|l| l.strip_prefix("StorePath: "))
        .and_then(|p| p.trim().rsplit('/').next())
        .and_then(|name| name.get(..32))
        .unwrap_or("");
    text.lines()
        .filter_map(|l| l.strip_prefix("References:"))
        .flat_map(str::split_whitespace)
        .filter_map(|name| {
            let hash = name.get(..32)?;
            let valid = name.as_bytes().get(32) == Some(&b'-')
                && hash
                    .bytes()
                    .all(|b| b"0123456789abcdfghijklmnpqrsvwxyz".contains(&b));
            (valid && hash != own).then(|| (hash.to_string(), name.to_string()))
        })
        .collect()
}

impl State {
    /// Start background prefetches for the references of `narinfo`.
    fn prefetch_references(self: &Arc<Self>, narinfo: &[u8]) {
        for (hash, name) in references(narinfo) {
            {
                let mut seen = self.seen.lock().expect("prefetch seen poisoned");
                if seen.len() >= MAX_SEEN {
                    seen.clear();
                }
                if !seen.insert(hash.clone()) {
                    continue;
                }
            }
            let state = Arc::clone(self);
            tokio::spawn(async move { state.prefetch_one(&hash, &name).await });
        }
    }

    async fn prefetch_one(self: &Arc<Self>, hash: &str, name: &str) {
        // A path already valid locally is never requested by Nix: skip it and its subtree.
        let path = self.store_dir.join(name);
        if tokio::task::spawn_blocking(move || Path::new(&path).exists())
            .await
            .unwrap_or(false)
        {
            return;
        }
        let Ok(_permit) = Arc::clone(&self.permits).acquire_owned().await else {
            return;
        };
        // Registered only now that the fetch really starts, so a Nix request never waits
        // behind a prefetch that is still queued for a permit.
        let (done, waiter) = watch::channel(());
        self.inflight
            .lock()
            .expect("prefetch inflight poisoned")
            .insert(hash.to_string(), waiter);
        let fetched = self.inner.fetch(&StoreHash::new(hash)).await;
        self.inflight
            .lock()
            .expect("prefetch inflight poisoned")
            .remove(hash);
        drop(done);
        let Ok(response) = fetched else {
            return;
        };
        if response.status != 200 {
            return;
        }
        let Ok(collected) = http_body_util::Limited::new(response.body, MAX_NARINFO_BYTES)
            .collect()
            .await
        else {
            return;
        };
        drop(_permit);
        let bytes = collected.to_bytes();
        self.prefetch_references(&bytes);
        if let (Some(decision), Some(c)) =
            (&self.raw_serve, crate::catalog::parse_correlation(&bytes))
        {
            crate::stats_body::observe_upstream_narinfo(&c, &bytes);
            decision
                .will_serve_raw_sized(c.nar_hash.as_str(), c.nar_size)
                .await;
        }
    }

    /// If a prefetch of `hash` is in flight, wait for it (bounded) so the caller's fetch
    /// is a cache hit instead of a second upstream request.
    async fn wait_inflight(&self, hash: &str) {
        let waiter = self
            .inflight
            .lock()
            .expect("prefetch inflight poisoned")
            .get(hash)
            .cloned();
        if let Some(mut waiter) = waiter {
            // `changed` errors once the prefetch task drops its sender. The bound only
            // guards against a prefetch that never ends; the inner source has its own timeouts.
            let _ = tokio::time::timeout(Duration::from_secs(30), waiter.changed()).await;
        }
    }
}

#[async_trait]
impl NarinfoSource for PrefetchingNarinfoSource {
    async fn fetch(&self, store_hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
        self.fetch_within(store_hash, None).await
    }

    async fn fetch_within(
        &self,
        store_hash: &StoreHash,
        budget: Option<Duration>,
    ) -> Result<UpstreamResponse, SourceError> {
        self.state.wait_inflight(store_hash.as_str()).await;
        let response = self.state.inner.fetch_within(store_hash, budget).await?;
        if response.status != 200 {
            return Ok(response);
        }
        let UpstreamResponse {
            status,
            headers,
            body,
        } = response;
        let bytes: Bytes = http_body_util::Limited::new(body, MAX_NARINFO_BYTES)
            .collect()
            .await
            .map_err(|e| {
                SourceError::Upstream(format!(
                    "reading narinfo body (or exceeds {MAX_NARINFO_BYTES} B): {e}"
                ))
            })?
            .to_bytes();
        self.state
            .seen
            .lock()
            .expect("prefetch seen poisoned")
            .insert(store_hash.as_str().to_string());
        self.state.prefetch_references(&bytes);
        Ok(UpstreamResponse {
            status,
            headers,
            body: crate::body::full(bytes),
        })
    }
}

/// Remembers [`RawServeDecision`] answers for [`RAW_DECISION_TTL`] and single-flights
/// concurrent asks for the same NarHash (see the module doc).
pub struct MemoRawServe {
    inner: Arc<dyn RawServeDecision>,
    memo: Mutex<HashMap<String, (bool, std::time::Instant)>>,
    inflight: Mutex<HashMap<String, watch::Receiver<Option<bool>>>>,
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
        let (sender, waiter) = {
            let mut inflight = self.inflight.lock().expect("raw inflight poisoned");
            match inflight.get(nar_hash) {
                Some(w) => (None, w.clone()),
                None => {
                    let (tx, rx) = watch::channel(None);
                    inflight.insert(nar_hash.to_string(), rx.clone());
                    (Some(tx), rx)
                }
            }
        };
        let Some(sender) = sender else {
            let mut waiter = waiter;
            // Copy the value out so no watch guard is held across the fallback await.
            let answer =
                tokio::time::timeout(Duration::from_secs(30), waiter.wait_for(Option::is_some))
                    .await
                    .ok()
                    .and_then(|r| r.ok().map(|v| v.unwrap_or(false)));
            return match answer {
                Some(v) => v,
                // The deciding task ended without an answer (or took too long): decide here.
                None => self.inner.will_serve_raw_sized(nar_hash, nar_size).await,
            };
        };
        let v = self.inner.will_serve_raw_sized(nar_hash, nar_size).await;
        {
            let mut memo = self.memo.lock().expect("raw memo poisoned");
            if memo.len() >= MAX_SEEN {
                memo.clear();
            }
            memo.insert(nar_hash.to_string(), (v, std::time::Instant::now()));
        }
        self.inflight
            .lock()
            .expect("raw inflight poisoned")
            .remove(nar_hash);
        let _ = sender.send(Some(v));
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
             NarHash: sha256:x\nNarSize: 1\nReferences: {hash}-pkg {}\n",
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
                });
            };
            Ok(UpstreamResponse {
                status: 200,
                headers: http::HeaderMap::new(),
                body: crate::body::full(narinfo(h.as_str(), refs).into()),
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
        // B is being prefetched now; Nix's request for it must wait, not refetch.
        assert_eq!(source.fetch(&StoreHash::new(B)).await.unwrap().status, 200);
        for _ in 0..50 {
            if inner.fetches.lock().unwrap().contains_key(C) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let fetches = inner.fetches.lock().unwrap().clone();
        assert_eq!(fetches.get(C), Some(&1), "C prefetched once: {fetches:?}");
        // B: once by the prefetch, then once by the waiting request (a cache hit in production).
        assert_eq!(fetches.get(B), Some(&2), "{fetches:?}");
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
