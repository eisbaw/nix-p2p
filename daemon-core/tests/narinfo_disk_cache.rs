//! task-8 acceptance: the persistent narinfo disk cache layered under
//! `NarinfoSource`, plus task-4's deferred correlation-persistence steady state.
//!
//! Every test drives REAL disk I/O against a throwaway temp dir and, where it
//! matters, a fresh cache instance over the SAME dir to model a daemon restart.
//! An injected clock drives TTL expiry without sleeping. Each negative/poison
//! assertion is written so it goes RED if the behaviour under test is removed
//! (noted at the assertion) - the oracle-bite discipline the review gate wants.

mod common;

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use daemon_core::narinfo_cache::{NEGATIVE_TTL, POSITIVE_TTL};
use daemon_core::{
    App, CacheInfo, Clock, CorrelationStore, NarBody, NarCatalog, NarKey, NarSource,
    NarinfoDiskCache, NarinfoSource, NullCorrelation, RawUpstream, SourceError, StoreHash,
    UpstreamResponse,
};
use http::HeaderMap;
use http_body_util::{BodyExt, Full};

// ---- temp dir with cleanup --------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("nixp2p-nic-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---- manual clock -----------------------------------------------------------

#[derive(Clone)]
struct ManualClock(Arc<AtomicU64>);

impl ManualClock {
    fn new(secs: u64) -> ManualClock {
        ManualClock(Arc::new(AtomicU64::new(secs)))
    }
    fn advance(&self, secs: u64) {
        self.0.fetch_add(secs, Ordering::Relaxed);
    }
}

impl Clock for ManualClock {
    fn now_unix_secs(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

// ---- reconfigurable fake upstream narinfo source ----------------------------

#[derive(Clone)]
enum Behavior {
    /// Upstream 404 (path absent).
    Missing,
    /// Upstream 200 with these verbatim narinfo bytes (may be truncated).
    Body(Vec<u8>),
    /// Upstream 404 carrying the lan-share DELEGATION header (no peer holds the path).
    Delegated404,
}

struct FakeUpstream {
    hits: AtomicUsize,
    behavior: Mutex<Behavior>,
}

impl FakeUpstream {
    fn new(behavior: Behavior) -> Arc<FakeUpstream> {
        Arc::new(FakeUpstream {
            hits: AtomicUsize::new(0),
            behavior: Mutex::new(behavior),
        })
    }
    fn set(&self, behavior: Behavior) {
        *self.behavior.lock().unwrap() = behavior;
    }
    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

fn full(bytes: Vec<u8>) -> NarBody {
    Full::new(Bytes::from(bytes))
        .map_err(|n| match n {})
        .boxed()
}

#[async_trait]
impl NarinfoSource for FakeUpstream {
    async fn fetch(&self, _hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        match self.behavior.lock().unwrap().clone() {
            Behavior::Missing => Ok(UpstreamResponse {
                status: 404,
                headers: HeaderMap::new(),
                body: full(b"not found\n".to_vec()),
                source: None,
            }),
            Behavior::Delegated404 => {
                let mut headers = HeaderMap::new();
                headers.insert(
                    daemon_core::narinfo_cache::DELEGATED_404,
                    "1".parse().unwrap(),
                );
                Ok(UpstreamResponse {
                    status: 404,
                    headers,
                    body: full(b"not found\n".to_vec()),
                    source: None,
                })
            }
            Behavior::Body(bytes) => {
                let mut headers = HeaderMap::new();
                headers.insert(
                    http::header::CONTENT_TYPE,
                    "text/x-nix-narinfo".parse().unwrap(),
                );
                Ok(UpstreamResponse {
                    status: 200,
                    headers,
                    body: full(bytes),
                    source: None,
                })
            }
        }
    }
}

async fn body_bytes(resp: UpstreamResponse) -> Vec<u8> {
    resp.body.collect().await.unwrap().to_bytes().to_vec()
}

// A well-formed narinfo body with a chosen token/hash/size.
fn narinfo(store_path: &str, token: &str, hash: &str, size: u64) -> Vec<u8> {
    format!(
        "StorePath: /nix/store/{store_path}\n\
         URL: nar/{token}\n\
         Compression: xz\n\
         FileHash: sha256:0000000000000000000000000000000000000000000000000000\n\
         FileSize: 100\n\
         NarHash: {hash}\n\
         NarSize: {size}\n\
         References: \n\
         Sig: nix-p2p-test-1:AAAA==\n"
    )
    .into_bytes()
}

const HASH: &str = "0a0lslqb6gbqnj6xqjlaljjqg6kgb3wz";

// =============================================================================
// AC#1 - repeat lookups served from disk; upstream narinfo hits == 0 second run
// =============================================================================

#[tokio::test]
async fn ac1_repeat_lookup_is_served_from_disk_not_upstream() {
    let dir = TempDir::new("ac1");
    let body = narinfo(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x",
        "1abc.nar.xz",
        "sha256:deadbeef",
        4096,
    );
    let upstream = FakeUpstream::new(Behavior::Body(body.clone()));
    let cache = NarinfoDiskCache::new(
        dir.path(),
        upstream.clone(),
        Arc::new(ManualClock::new(1000)),
    )
    .unwrap();

    // First run: cold cache -> upstream consulted once, bytes cached.
    let first = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(first.status, 200);
    assert_eq!(
        body_bytes(first).await,
        body,
        "first run serves upstream bytes"
    );
    assert_eq!(
        upstream.hits(),
        1,
        "first run must reach upstream (nonzero pairing)"
    );

    // Second run: served from disk, upstream NOT touched again.
    let second = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(second.status, 200);
    assert_eq!(
        body_bytes(second).await,
        body,
        "second run serves the same bytes from disk"
    );
    // The oracle: the daemon-layer saw TWO requests (nonzero), upstream saw the
    // SAME one (0 new on the second run). Without the disk cache this would be 2.
    assert_eq!(
        upstream.hits(),
        1,
        "second run adds ZERO upstream narinfo hits"
    );
}

/// A leaf path's narinfo as cache.nixos.org sends it (no References line, a real
/// signed body) and with an empty one: both are cached and the repeat is served from disk.
#[tokio::test]
async fn a_leaf_narinfo_with_absent_or_empty_references_is_served_from_disk() {
    let real = include_bytes!("real-corpus/coreutils.narinfo").to_vec();
    let empty = String::from_utf8(real.clone())
        .unwrap()
        .replace("Deriver:", "References: \nDeriver:")
        .into_bytes();
    for (shape, body) in [("absent", real), ("empty", empty)] {
        let dir = TempDir::new(&format!("leaf-{shape}"));
        let upstream = FakeUpstream::new(Behavior::Body(body.clone()));
        let cache = NarinfoDiskCache::new(
            dir.path(),
            upstream.clone(),
            Arc::new(ManualClock::new(1000)),
        )
        .unwrap();
        let hash = StoreHash::new("5k1cggdm36x8mr0pldpqdfnk15vs7371");
        let first = {
            let r = cache.fetch(&hash).await;
            cache.settled().await;
            r
        }
        .unwrap();
        assert_eq!(body_bytes(first).await, body, "{shape}: first fetch");
        let second = {
            let r = cache.fetch(&hash).await;
            cache.settled().await;
            r
        }
        .unwrap();
        assert_eq!(body_bytes(second).await, body, "{shape}: repeat from disk");
        assert_eq!(
            upstream.hits(),
            1,
            "{shape}: the repeat must not reach upstream"
        );
    }
}

// =============================================================================
// AC#2 - negative AND positive caching, both TTLs, both directions
// =============================================================================

#[tokio::test]
async fn ac2_negative_then_positive_caching_with_ttl_expiry() {
    let dir = TempDir::new("ac2");
    let clock = ManualClock::new(1_000_000);
    let upstream = FakeUpstream::new(Behavior::Missing);
    let cache =
        NarinfoDiskCache::new(dir.path(), upstream.clone(), Arc::new(clock.clone())).unwrap();

    // --- negative direction ---------------------------------------------------
    // 1. 404 fetched and negatively cached.
    let r = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(r.status, 404);
    assert_eq!(upstream.hits(), 1);

    // 2. Upstream now PUBLISHES the path...
    let published = narinfo(
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-y",
        "2xyz.nar.xz",
        "sha256:published",
        8192,
    );
    upstream.set(Behavior::Body(published.clone()));

    // ...but within the negative TTL the daemon still serves the cached 404 and
    // does NOT re-hit upstream. RED if negative caching is removed: hits->2, 200.
    clock.advance(NEGATIVE_TTL.as_secs() - 1);
    let r = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(
        r.status, 404,
        "404 persists during the negative TTL after publication"
    );
    assert_eq!(
        upstream.hits(),
        1,
        "negative TTL suppresses the upstream re-fetch"
    );

    // 3. Past the negative TTL the entry expires and the fetch succeeds.
    clock.advance(2); // now >= NEGATIVE_TTL since the cache time
    let r = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(
        r.status, 200,
        "after negative-TTL expiry the published path is fetched"
    );
    assert_eq!(body_bytes(r).await, published);
    assert_eq!(upstream.hits(), 2, "expiry triggers exactly one re-fetch");

    // --- positive direction ---------------------------------------------------
    // 4. The 200 is now positively cached. Upstream goes away (404 again)...
    upstream.set(Behavior::Missing);
    // ...within the positive TTL the cached 200 is still served, no re-fetch.
    clock.advance(POSITIVE_TTL.as_secs() - 10);
    let r = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(r.status, 200, "200 persists during the positive TTL");
    assert_eq!(body_bytes(r).await, published);
    assert_eq!(
        upstream.hits(),
        2,
        "positive TTL suppresses the upstream re-fetch"
    );

    // 5. Past the positive TTL the entry expires and upstream is consulted again.
    clock.advance(20);
    let r = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(
        r.status, 404,
        "after positive-TTL expiry the (now-absent) path 404s"
    );
    assert_eq!(
        upstream.hits(),
        3,
        "positive expiry triggers exactly one re-fetch"
    );
}

// =============================================================================
// AC#3 - byte-verbatim through cache AND across a restart, gnarly narinfos
// =============================================================================

fn gnarly_corpus() -> Vec<(&'static str, Vec<u8>)> {
    let base_store = "cccccccccccccccccccccccccccccccc-pkg";
    vec![
        (
            "unknown-fields-and-odd-order",
            b"Sig: cache.nixos.org-1:ZZZZ==\n\
              StorePath: /nix/store/cccccccccccccccccccccccccccccccc-pkg\n\
              X-Weird-Header: yes it is\n\
              URL: nar/odd.nar.zst\n\
              NarHash: sha256:oddorder00000000000000000000000000000000000000000000\n\
              NarSize: 123\n\
              References: cccccccccccccccccccccccccccccccc-pkg\n\
              Compression: zstd\n\
              FileHash: sha256:file0000\n\
              FileSize: 77\n"
                .to_vec(),
        ),
        (
            "multiple-sig-lines-absent-deriver",
            b"StorePath: /nix/store/cccccccccccccccccccccccccccccccc-pkg\n\
              URL: nar/multi.nar.xz\n\
              Compression: xz\n\
              FileHash: sha256:file1111\n\
              FileSize: 88\n\
              NarHash: sha256:multi000000000000000000000000000000000000000000000000\n\
              NarSize: 456\n\
              References: \n\
              Sig: key-a:AAAA==\n\
              Sig: key-b:BBBB==\n\
              Sig: key-c:CCCC==\n"
                .to_vec(),
        ),
        (
            "empty-references-leaf",
            narinfo(
                base_store,
                "leaf.nar.xz",
                "sha256:leaf0000000000000000000000000000000000000000000000000",
                42,
            ),
        ),
        (
            "crlf-line-endings",
            b"StorePath: /nix/store/cccccccccccccccccccccccccccccccc-pkg\r\n\
              URL: nar/crlf.nar.xz\r\n\
              Compression: xz\r\n\
              FileHash: sha256:filecrlf\r\n\
              FileSize: 99\r\n\
              NarHash: sha256:crlf00000000000000000000000000000000000000000000000000\r\n\
              NarSize: 789\r\n\
              References: \r\n\
              Sig: key:DDDD==\r\n"
                .to_vec(),
        ),
    ]
}

#[tokio::test]
async fn ac3_verbatim_bytes_through_cache_and_across_restart() {
    for (tag, body) in gnarly_corpus() {
        let dir = TempDir::new(&format!("ac3-{tag}"));
        let clock = Arc::new(ManualClock::new(500));

        // Pass 1: cold cache stores the upstream bytes and serves them verbatim.
        let upstream = FakeUpstream::new(Behavior::Body(body.clone()));
        let cache = NarinfoDiskCache::new(dir.path(), upstream.clone(), clock.clone()).unwrap();
        let served = {
            let r = cache.fetch(&StoreHash::new(HASH)).await;
            cache.settled().await;
            r
        }
        .unwrap();
        assert_eq!(
            body_bytes(served).await,
            body,
            "[{tag}] served bytes verbatim on write"
        );
        assert_eq!(upstream.hits(), 1);
        drop(cache);

        // Pass 2 (RESTART): a fresh cache over the SAME dir with an upstream that
        // would 404 - so a byte-identical result can ONLY come from disk.
        let dead = FakeUpstream::new(Behavior::Missing);
        let cache2 = NarinfoDiskCache::new(dir.path(), dead.clone(), clock.clone()).unwrap();
        let served = {
            let r = cache2.fetch(&StoreHash::new(HASH)).await;
            cache2.settled().await;
            r
        }
        .unwrap();
        assert_eq!(served.status, 200, "[{tag}] restart serves the cached 200");
        assert_eq!(
            body_bytes(served).await,
            body,
            "[{tag}] bytes identical across restart"
        );
        assert_eq!(
            dead.hits(),
            0,
            "[{tag}] restart served from disk, upstream untouched"
        );
    }
}

// =============================================================================
// AC#4 - validate-then-atomic-rename: truncation never cached; corrupt discarded
// =============================================================================

fn entry_file(dir: &TempDir, hash: &str) -> PathBuf {
    dir.path().join(format!("{hash}.nic"))
}

/// A DELEGATED 404 (no peer holds the path) is never negative-cached: no entry is
/// written and the next request asks the inner source again, so a peer that gains the
/// path is picked up at once. A plain upstream 404 still caches (the control case).
#[tokio::test]
async fn a_delegated_404_is_never_negative_cached_but_a_plain_one_is() {
    let hash = StoreHash::new("0123456789abcdfghijklmnpqrsvwxyz");
    // Plain 404: cached; one upstream hit.
    let dir = TempDir::new("plain404");
    let upstream = FakeUpstream::new(Behavior::Missing);
    let clock = Arc::new(ManualClock::new(1000));
    let cache = NarinfoDiskCache::new(dir.path(), upstream.clone(), clock.clone()).unwrap();
    assert_eq!(cache.fetch(&hash).await.unwrap().status, 404);
    cache.settled().await;
    assert!(
        entry_file(&dir, hash.as_str()).exists(),
        "a plain upstream 404 is cached"
    );
    assert_eq!(cache.fetch(&hash).await.unwrap().status, 404);
    assert_eq!(upstream.hits.load(Ordering::SeqCst), 1, "served from disk");

    // Delegated 404: no entry, and the source is asked again next time.
    let dir = TempDir::new("delegated404");
    let upstream = FakeUpstream::new(Behavior::Delegated404);
    let cache = NarinfoDiskCache::new(dir.path(), upstream.clone(), clock).unwrap();
    assert_eq!(cache.fetch(&hash).await.unwrap().status, 404);
    cache.settled().await;
    assert!(
        !entry_file(&dir, hash.as_str()).exists(),
        "a delegated 404 writes no entry"
    );
    assert_eq!(cache.fetch(&hash).await.unwrap().status, 404);
    assert_eq!(upstream.hits.load(Ordering::SeqCst), 2, "asked again");
}

#[tokio::test]
async fn ac4_truncated_narinfo_never_enters_the_cache() {
    let dir = TempDir::new("ac4-trunc");
    // A mid-body truncation: cut off before the Sig line.
    let truncated = b"StorePath: /nix/store/dddddddddddddddddddddddddddddddd-z\n\
        URL: nar/trunc.nar.xz\n\
        NarHash: sha256:trunc0000000000000000000000000000000000\n\
        NarSize: 20"
        .to_vec();
    let upstream = FakeUpstream::new(Behavior::Body(truncated.clone()));
    let cache =
        NarinfoDiskCache::new(dir.path(), upstream.clone(), Arc::new(ManualClock::new(1))).unwrap();

    // The truncated body is passed through (the client re-verifies), but the
    // validate-then-rename gate keeps it OUT of the cache.
    let r = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(
        body_bytes(r).await,
        truncated,
        "truncated bytes forwarded, not swallowed"
    );
    assert!(
        !entry_file(&dir, HASH).exists(),
        "no cache entry was written for a truncated narinfo"
    );
    assert_eq!(upstream.hits(), 1);

    // A second request must RE-FETCH (nothing was cached). RED if validate-then-
    // rename is removed: the truncated bytes would be on disk and hits stays 1.
    let _ = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(
        upstream.hits(),
        2,
        "truncated narinfo was never cached, so it refetches"
    );

    // Once upstream serves a complete narinfo, caching resumes normally.
    let full = narinfo(
        "dddddddddddddddddddddddddddddddd-z",
        "trunc.nar.xz",
        "sha256:complete",
        20,
    );
    upstream.set(Behavior::Body(full.clone()));
    let _ = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert!(entry_file(&dir, HASH).exists(), "a complete narinfo caches");
    let before = upstream.hits();
    let r = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(body_bytes(r).await, full);
    assert_eq!(upstream.hits(), before, "now served from disk");
}

#[tokio::test]
async fn ac4_corrupt_cache_entry_is_discarded_and_refetched_never_served() {
    let dir = TempDir::new("ac4-corrupt");
    let good = narinfo(
        "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee-w",
        "ok.nar.xz",
        "sha256:good",
        64,
    );
    let upstream = FakeUpstream::new(Behavior::Body(good.clone()));
    let cache =
        NarinfoDiskCache::new(dir.path(), upstream.clone(), Arc::new(ManualClock::new(1))).unwrap();

    // Populate a valid entry.
    let _ = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(upstream.hits(), 1);
    assert!(entry_file(&dir, HASH).exists());

    // Corrupt the on-disk entry (garbage that fails frame + narinfo validation).
    std::fs::write(entry_file(&dir, HASH), b"THIS IS NOT A VALID FRAME").unwrap();

    // The corrupt entry is discarded and the fetch falls through to upstream; the
    // corrupt bytes are NEVER served. RED if corrupt entries were served: the
    // body would be the garbage and hits would stay 1.
    let r = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(
        body_bytes(r).await,
        good,
        "refetched good bytes, not the corrupt entry"
    );
    assert_eq!(upstream.hits(), 2, "corrupt entry forced a refetch");
}

// =============================================================================
// task-4 deferred steady-state: warm-on-disk daemon dispatches SignedNarHash
// =============================================================================

const TOKEN: &str = "corr1234.nar.xz";
const NARHASH: &str = "sha256:corr00000000000000000000000000000000000000000000000000";
const NARSIZE: u64 = 4096;

#[derive(Debug, Clone, PartialEq)]
enum SeenKey {
    Signed {
        hash: String,
        hint: String,
        size: Option<u64>,
    },
    Path(String),
}

/// A p2p-style NAR source keyed purely on the signed NarHash (no URL knowledge),
/// recording which key variant reached it - the task-4 seam pattern.
struct FakeP2pNar {
    hash: String,
    bytes: Vec<u8>,
    seen: Arc<Mutex<Vec<SeenKey>>>,
}

#[async_trait]
impl NarSource for FakeP2pNar {
    async fn resolve(
        &self,
        key: &NarKey,
        expected_size: Option<daemon_core::SignedNarSize>,
    ) -> Result<UpstreamResponse, SourceError> {
        match key {
            NarKey::SignedNarHash {
                hash,
                upstream_hint,
                ..
            } => {
                self.seen.lock().unwrap().push(SeenKey::Signed {
                    hash: hash.as_str().to_string(),
                    hint: upstream_hint.as_str().to_string(),
                    size: expected_size.map(|size| size.get()),
                });
                if hash.as_str() != self.hash {
                    return Err(SourceError::Unreachable("unknown hash".into()));
                }
                let mut headers = HeaderMap::new();
                headers.insert(http::header::CONTENT_LENGTH, self.bytes.len().into());
                Ok(UpstreamResponse {
                    status: 200,
                    headers,
                    body: full(self.bytes.clone()),
                    source: None,
                })
            }
            NarKey::UpstreamPath(token) => {
                self.seen
                    .lock()
                    .unwrap()
                    .push(SeenKey::Path(token.as_str().to_string()));
                Err(SourceError::Unreachable("p2p source has no URL".into()))
            }
        }
    }
}

struct Dead;

#[async_trait]
impl RawUpstream for Dead {
    async fn get(&self, _: &str) -> Result<UpstreamResponse, SourceError> {
        Err(SourceError::Unreachable("unused".into()))
    }
}

#[tokio::test]
async fn warm_on_disk_daemon_dispatches_signed_nar_hash_after_in_memory_cold_restart() {
    let dir = TempDir::new("corr");
    let clock = Arc::new(ManualClock::new(1000));
    let body = narinfo(
        "ffffffffffffffffffffffffffffffff-app",
        TOKEN,
        NARHASH,
        NARSIZE,
    );

    // --- process 1: serve the narinfo so it lands on disk --------------------
    {
        let upstream = FakeUpstream::new(Behavior::Body(body.clone()));
        let cache = Arc::new(NarinfoDiskCache::new(dir.path(), upstream, clock.clone()).unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let app = Arc::new(App {
            narinfo: cache.clone(),
            nar: Arc::new(FakeP2pNar {
                hash: NARHASH.into(),
                bytes: b"nar".to_vec(),
                seen,
            }),
            passthrough: Arc::new(Dead),
            cache_info: CacheInfo::default(),
            catalog: Arc::new(NarCatalog::new()),
            upstream_label: "test-upstream".to_string(),
            nar_url_base: None,
            correlation: cache.clone(),
            raw_serve: Arc::new(daemon_core::NoRawServe),
            public_allowlist: Arc::new(daemon_core::PublicNarAllowlist::disabled()),

            post_fetch_announce: None,
        });
        let (addr, _d) = common::spawn_app(app).await;
        let r = common::get(addr, &format!("/{HASH}.narinfo")).await;
        assert_eq!(r.status, Some(200), "narinfo served and cached to disk");
        // The disk write is in the background; the "restart" below must see it.
        cache.settled().await;
    }

    // --- process 2 (RESTART): fresh in-memory catalog, same cache dir --------
    // A warm Nix client skips the narinfo GET and requests only the NAR. The
    // in-memory catalog is empty, so the SignedNarHash dispatch can ONLY come
    // from the persisted correlation derived from the on-disk narinfo.
    let canned = b"nix-archive-1 WARM DISK NAR".to_vec();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let dead_upstream = FakeUpstream::new(Behavior::Missing);
    let cache2 = Arc::new(NarinfoDiskCache::new(dir.path(), dead_upstream, clock.clone()).unwrap());
    let app = Arc::new(App {
        narinfo: cache2.clone(),
        nar: Arc::new(FakeP2pNar {
            hash: NARHASH.into(),
            bytes: canned.clone(),
            seen: seen.clone(),
        }),
        passthrough: Arc::new(Dead),
        cache_info: CacheInfo::default(),
        catalog: Arc::new(NarCatalog::new()), // COLD in memory
        upstream_label: "test-upstream".to_string(),
        nar_url_base: None,
        correlation: cache2.clone(),
        raw_serve: Arc::new(daemon_core::NoRawServe),
        public_allowlist: Arc::new(daemon_core::PublicNarAllowlist::disabled()),

        post_fetch_announce: None,
    });
    let (addr, _d) = common::spawn_app(app).await;

    // Request ONLY the NAR - no narinfo GET this lifetime.
    let nar = common::get(addr, &format!("/nar/{TOKEN}")).await;
    assert_eq!(
        nar.status,
        Some(200),
        "warm-on-disk daemon resolved the NAR"
    );
    assert_eq!(nar.body, canned, "served the p2p source's bytes");

    let seen = seen.lock().unwrap();
    assert_eq!(
        *seen,
        vec![SeenKey::Signed {
            hash: NARHASH.to_string(),
            hint: TOKEN.to_string(),
            size: Some(NARSIZE),
        }],
        "persisted correlation must dispatch SignedNarHash, NOT the UpstreamPath fallback"
    );
}

#[tokio::test]
async fn warm_on_disk_correlation_survives_past_positive_ttl() {
    // The correlation path deliberately ignores the positive TTL: token -> hash is
    // immutable (content-addressed token), and expiring it would drop a warm p2p
    // daemon to the UpstreamPath fallback it cannot resolve. Guard that asymmetry
    // so it stays a decision, not an accident.
    let dir = TempDir::new("corr-ttl");
    let clock = ManualClock::new(1000);
    let body = narinfo(
        "ffffffffffffffffffffffffffffffff-app",
        TOKEN,
        NARHASH,
        NARSIZE,
    );
    let upstream = FakeUpstream::new(Behavior::Body(body));
    let cache = NarinfoDiskCache::new(dir.path(), upstream, Arc::new(clock.clone())).unwrap();

    // Populate the entry, then jump well past the positive TTL.
    let _ = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    clock.advance(POSITIVE_TTL.as_secs() + 10_000);

    // fetch() would now MISS (TTL honoured), but correlation still resolves.
    let meta = cache
        .meta_for_token(TOKEN)
        .await
        .expect("correlation survives TTL expiry");
    assert_eq!(meta.nar_hash.as_str(), NARHASH);
    assert_eq!(meta.nar_size, NARSIZE);
}

#[tokio::test]
async fn without_persisted_correlation_the_same_request_falls_back_to_upstream_path() {
    // The bite for the test above: with NullCorrelation (no persisted state) the
    // identical cold-in-memory NAR request takes the UpstreamPath fallback. This
    // proves the persisted correlation is what carries SignedNarHash, not routing.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let app = Arc::new(App {
        narinfo: FakeUpstream::new(Behavior::Missing),
        nar: Arc::new(FakeP2pNar {
            hash: NARHASH.into(),
            bytes: b"x".to_vec(),
            seen: seen.clone(),
        }),
        passthrough: Arc::new(Dead),
        cache_info: CacheInfo::default(),
        catalog: Arc::new(NarCatalog::new()),
        upstream_label: "test-upstream".to_string(),
        nar_url_base: None,
        correlation: Arc::new(NullCorrelation),
        raw_serve: Arc::new(daemon_core::NoRawServe),
        public_allowlist: Arc::new(daemon_core::PublicNarAllowlist::disabled()),

        post_fetch_announce: None,
    });
    let (addr, _d) = common::spawn_app(app).await;

    let nar = common::get(addr, &format!("/nar/{TOKEN}")).await;
    assert_eq!(
        nar.status,
        Some(502),
        "no correlation -> UpstreamPath -> p2p source rejects it"
    );
    assert_eq!(
        *seen.lock().unwrap(),
        vec![SeenKey::Path(TOKEN.to_string())]
    );
}

// =============================================================================
// AC#3 (task-13): a WRITE FAILURE in the narinfo cache DEGRADES TO PASSTHROUGH -
// the upstream bytes are still served and no poison (and no tmp) entry lands.
// =============================================================================

/// A disk-full / unwritable cache must NOT fail the request and must NOT cache a
/// partial entry: caching is an optimisation, correctness never depends on it.
/// HONEST SCOPE (codex re-gate): this makes `.tmp` unwritable so `write_durably`'s
/// `File::create` fails - the ENOSPC-at-open manifestation. ENOSPC-mid-write and
/// EACCES take the SAME best-effort `install()` branch (`write_durably` returns
/// `Err` -> tmp cleaned -> upstream bytes served), so the passthrough + no-poison
/// + no-tmp-residue invariant asserted here holds for all of them; a size-limited
/// tmpfs (needed to fail a byte-N write) is not rootless-mountable in CI.
#[cfg(unix)]
#[tokio::test]
async fn narinfo_cache_write_failure_degrades_to_passthrough_never_poisons() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("enospc");
    let body = narinfo(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x",
        "1abc.nar.xz",
        "sha256:deadbeef",
        4096,
    );
    let upstream = FakeUpstream::new(Behavior::Body(body.clone()));
    let cache = NarinfoDiskCache::new(
        dir.path(),
        upstream.clone(),
        Arc::new(ManualClock::new(1000)),
    )
    .unwrap();

    // Make the staging area unwritable AFTER construction (new() created it):
    // every subsequent `File::create` under .tmp now fails, modelling ENOSPC.
    let tmp = dir.path().join(".tmp");
    let mut perms = std::fs::metadata(&tmp).unwrap().permissions();
    perms.set_mode(0o500); // r-x: create() inside fails
    std::fs::set_permissions(&tmp, perms).unwrap();

    // Fetch #1: the write fails, but the upstream bytes are served VERBATIM.
    let first = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(first.status, 200);
    assert_eq!(
        body_bytes(first).await,
        body,
        "an unwritable cache must still serve the upstream body verbatim"
    );
    assert_eq!(upstream.hits(), 1);

    // No poison landed: no .nic entry exists, so fetch #2 refetches (passthrough),
    // it does not serve a partial/corrupt cached file.
    let nic_files: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "nic"))
        .collect();
    assert!(
        nic_files.is_empty(),
        "a failed write must leave NO cache entry, found {nic_files:?}"
    );
    // And no partial tmp residue leaked (the write-failure branch cleans up).
    let tmp_residue = std::fs::read_dir(&tmp).unwrap().flatten().count();
    assert_eq!(tmp_residue, 0, "a failed write must leave no .tmp residue");

    let second = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(body_bytes(second).await, body);
    assert_eq!(
        upstream.hits(),
        2,
        "with no entry written, the second fetch must reach upstream again \
         (proves passthrough, not a served partial)"
    );

    // Restore perms so TempDir::drop can clean up.
    let mut perms = std::fs::metadata(&tmp).unwrap().permissions();
    perms.set_mode(0o700);
    std::fs::set_permissions(&tmp, perms).unwrap();
}

// =============================================================================
// AC#3 (codex re-gate): the narinfo cache must NEVER cache a response the
// serving layer will reject, and must bound the buffered body at the cache layer.
// =============================================================================

use std::sync::atomic::AtomicUsize as AtomicUsize2;

/// A source returning a 200 with a chosen Transfer-Encoding header and body.
struct TeSource {
    hits: AtomicUsize2,
    body: Vec<u8>,
    te: String,
}

#[async_trait]
impl NarinfoSource for TeSource {
    async fn fetch(&self, _hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut headers = HeaderMap::new();
        headers.insert(http::header::TRANSFER_ENCODING, self.te.parse().unwrap());
        Ok(UpstreamResponse {
            status: 200,
            headers,
            body: full(self.body.clone()),
            source: None,
        })
    }
}

/// #2a: a 200 carrying an unsupported transfer-coding (which the serving layer
/// turns into a 502) must NOT be cached - else request #2 would be a HIT serving
/// 200, smuggling an error response into the cache as a positive.
#[tokio::test]
async fn unsupported_transfer_coding_200_is_not_cached() {
    let dir = TempDir::new("te-nocache");
    // A well-formed narinfo BODY (so is_well_formed passes) but an unsupported
    // `chunked, chunked` coding (so the server would 502 it).
    let body = narinfo(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x",
        "1abc.nar.xz",
        "sha256:deadbeef",
        4096,
    );
    let upstream = Arc::new(TeSource {
        hits: AtomicUsize2::new(0),
        body,
        te: "chunked, chunked".to_string(),
    });
    let cache = NarinfoDiskCache::new(
        dir.path(),
        upstream.clone(),
        Arc::new(ManualClock::new(1000)),
    )
    .unwrap();

    // Two fetches: neither may install a positive entry.
    let _ = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    let nic: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "nic"))
        .collect();
    assert!(
        nic.is_empty(),
        "an unsupported-coding 200 must NOT be cached, found {nic:?}"
    );
    let _ = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(
        upstream.hits.load(Ordering::SeqCst),
        2,
        "request #2 must reach upstream again (no cached 200 smuggled in)"
    );
}

/// #6: the CACHE-LAYER buffer bound bites - an oversized narinfo body is rejected
/// by the cache's Limited reader (not only the server layer).
#[tokio::test]
async fn cache_layer_bounds_oversized_narinfo_body() {
    let dir = TempDir::new("oversize");
    // 3 MiB > MAX_NARINFO_BYTES (2 MiB): the Limited reader must error.
    let upstream = FakeUpstream::new(Behavior::Body(vec![b'x'; 3 * 1024 * 1024]));
    let cache = NarinfoDiskCache::new(
        dir.path(),
        upstream.clone(),
        Arc::new(ManualClock::new(1000)),
    )
    .unwrap();
    let result = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    };
    assert!(
        result.is_err(),
        "an oversized narinfo must be rejected at the cache layer, not buffered"
    );
    let nic = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "nic"))
        .count();
    assert_eq!(nic, 0, "no oversized entry may be cached");
}

/// A source returning a 200 with a malformed Connection header and a body.
struct BadConnSource {
    hits: AtomicUsize2,
    body: Vec<u8>,
}

#[async_trait]
impl NarinfoSource for BadConnSource {
    async fn fetch(&self, _hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut headers = HeaderMap::new();
        // obs-text fused into a token: malformed -> server 502s it.
        headers.insert(
            http::header::CONNECTION,
            http::HeaderValue::from_bytes(b"X-Hop\xff").unwrap(),
        );
        Ok(UpstreamResponse {
            status: 200,
            headers,
            body: full(self.body.clone()),
            source: None,
        })
    }
}

/// FIX 2a (companion): a 200 with a malformed Connection header (which the server
/// turns into a 502) must NOT be cached either - same never-cache-an-error rule.
#[tokio::test]
async fn malformed_connection_200_is_not_cached() {
    let dir = TempDir::new("conn-nocache");
    let body = narinfo(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x",
        "1abc.nar.xz",
        "sha256:deadbeef",
        4096,
    );
    let upstream = Arc::new(BadConnSource {
        hits: AtomicUsize2::new(0),
        body,
    });
    let cache = NarinfoDiskCache::new(
        dir.path(),
        upstream.clone(),
        Arc::new(ManualClock::new(1000)),
    )
    .unwrap();
    let _ = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    let _ = {
        let r = cache.fetch(&StoreHash::new(HASH)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    let nic = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "nic"))
        .count();
    assert_eq!(nic, 0, "a malformed-Connection 200 must not be cached");
    assert_eq!(
        upstream.hits.load(Ordering::SeqCst),
        2,
        "request #2 must reach upstream again (no cached 200)"
    );
}

// =============================================================================
// TASK-27 AC#1/#3 - the on-disk cache is bounded by an integer COUNT cap and
// evicts the oldest (coldest by fetched_at) entries, staying at or below the cap.
// ManualClock gives a deterministic LRU ordering (no wall-clock flake).
// =============================================================================

/// Nix base32 alphabet (32 symbols, no e/o/u/t) - the store-hash charset.
const B32: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";

/// A distinct VALID 32-char nix-base32 store hash per `i`: start from a known-good
/// hash and overwrite its leading chars with a base-32 encoding of `i`, so
/// different `i` yield different, still-valid keys (each names its own `.nic`).
fn hash_n(i: usize) -> String {
    let mut s = b"0a0lslqb6gbqnj6xqjlaljjqg6kgb3wz".to_vec();
    let mut v = i;
    let mut idx = 0;
    loop {
        s[idx] = B32[v % 32];
        v /= 32;
        idx += 1;
        if v == 0 {
            break;
        }
    }
    String::from_utf8(s).unwrap()
}

/// The sidecar log's magic line (pinned here: a format change must bump it).
const INDEX_MAGIC: &str = "NIXP2P-NARINFO-INDEX\t4";

/// Restart a cache over `dir` (which compacts the sidecar log to one install
/// record per live entry) and return the sidecar text.
fn restart_and_read_index(dir: &TempDir, clock: &ManualClock, cap: NonZeroUsize) -> String {
    let _cache = NarinfoDiskCache::with_max_entries(
        dir.path(),
        FakeUpstream::new(Behavior::Missing),
        Arc::new(clock.clone()),
        cap,
    )
    .unwrap();
    std::fs::read_to_string(dir.path().join("index")).unwrap()
}

/// Count the `.nic` entry files under `dir` (the sidecar `index` is not a `.nic`).
fn count_nic(dir: &TempDir) -> usize {
    std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "nic"))
        .count()
}

#[tokio::test]
async fn ac3_eviction_caps_entry_count_and_drops_the_oldest() {
    let dir = TempDir::new("ac3-evict");
    let clock = ManualClock::new(1_000);
    // A well-formed body; every request stores under its OWN store hash, so the
    // body content is immaterial - the .nic file name is the store hash.
    let body = narinfo(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x",
        "1abc.nar.xz",
        "sha256:deadbeef",
        4096,
    );
    let upstream = FakeUpstream::new(Behavior::Body(body));
    let cap = NonZeroUsize::new(3).unwrap();
    let cache = NarinfoDiskCache::with_max_entries(
        dir.path(),
        upstream.clone(),
        Arc::new(clock.clone()),
        cap,
    )
    .unwrap();

    // Install 5 distinct entries at strictly increasing fetched_at (advance the
    // manual clock between each), exceeding the cap of 3.
    let n = 5usize;
    for i in 0..n {
        clock.advance(10); // strictly-increasing fetched_at => deterministic LRU
        let r = {
            let r = cache.fetch(&StoreHash::new(hash_n(i))).await;
            cache.settled().await;
            r
        }
        .unwrap();
        assert_eq!(r.status, 200, "install {i} served");
    }

    // The cap holds: no more than 3 entries on disk. RED if eviction is removed
    // (all 5 would remain).
    assert_eq!(
        count_nic(&dir),
        3,
        "cache must stay at or below the count cap after exceeding it"
    );

    // The OLDEST two (i=0,1) were evicted; the NEWEST three (i=2,3,4) survive.
    // RED if eviction dropped the wrong end (or nothing).
    for i in 0..2 {
        assert!(
            !entry_file(&dir, &hash_n(i)).exists(),
            "oldest entry {i} must have been evicted"
        );
    }
    for i in 2..5 {
        assert!(
            entry_file(&dir, &hash_n(i)).exists(),
            "newest entry {i} must survive"
        );
    }
}

#[tokio::test]
async fn ac3_evicted_key_refetches_never_serves_stale() {
    // Correctness bite: an evicted entry is a cache MISS that re-fetches upstream,
    // never a stale/wrong serve. Prove it by changing the upstream body across the
    // eviction: the post-eviction fetch returns the CURRENT upstream bytes and
    // reaches upstream again (a stale serve would return the old bytes without a
    // new upstream hit).
    let dir = TempDir::new("ac3-refetch");
    let clock = ManualClock::new(1_000);
    let body_v1 = narinfo(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x",
        "v1.nar.xz",
        "sha256:aaaa",
        1,
    );
    let body_v2 = narinfo(
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-y",
        "v2.nar.xz",
        "sha256:bbbb",
        2,
    );
    let upstream = FakeUpstream::new(Behavior::Body(body_v1.clone()));
    let cap = NonZeroUsize::new(1).unwrap();
    let cache = NarinfoDiskCache::with_max_entries(
        dir.path(),
        upstream.clone(),
        Arc::new(clock.clone()),
        cap,
    )
    .unwrap();

    let a = hash_n(0);
    let b = hash_n(1);

    // 1. Cache A (body_v1).
    clock.advance(10);
    let r = {
        let r = cache.fetch(&StoreHash::new(&a)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(body_bytes(r).await, body_v1);
    assert_eq!(upstream.hits(), 1);
    assert!(entry_file(&dir, &a).exists());

    // 2. Upstream now serves body_v2. Fetch B: with cap=1 this EVICTS A.
    upstream.set(Behavior::Body(body_v2.clone()));
    clock.advance(10);
    let r = {
        let r = cache.fetch(&StoreHash::new(&b)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(body_bytes(r).await, body_v2);
    assert_eq!(upstream.hits(), 2);
    assert_eq!(count_nic(&dir), 1, "cap=1 holds");
    assert!(!entry_file(&dir, &a).exists(), "A was evicted");

    // 3. Re-fetch A: it was evicted, so this is a MISS -> refetch. It returns the
    // CURRENT upstream bytes (body_v2), NOT a stale body_v1, and reaches upstream
    // again. RED if eviction is removed: A would still be a HIT serving body_v1
    // and hits would stay 2.
    clock.advance(10);
    let r = {
        let r = cache.fetch(&StoreHash::new(&a)).await;
        cache.settled().await;
        r
    }
    .unwrap();
    assert_eq!(
        body_bytes(r).await,
        body_v2,
        "evicted key re-fetches fresh upstream bytes, never serves stale"
    );
    assert_eq!(
        upstream.hits(),
        3,
        "evicted key forced a refetch (proves miss, not a stale hit)"
    );
}

#[tokio::test]
async fn ac2_restart_warms_live_set_from_sidecar_not_a_nic_rescan() {
    // AC#2 (biting): a restart must learn the live set from the COMPACT SIDECAR,
    // not by re-scanning `.nic` bodies. We prove it by DELETING every `.nic` after
    // shutdown while keeping the sidecar: a full-`.nic`-rescan would then find ZERO
    // entries, but the sidecar still lists them. On restart the warmed count must
    // still be honoured - installing one more entry over the cap evicts a
    // (now-phantom) sidecar entry, so the sidecar keeps exactly `cap` live
    // records. RED under a mutation that ignores the sidecar and always rescans: the
    // warmed count would be 0, the new install would NOT evict, and the sidecar
    // would end with a single record.
    let dir = TempDir::new("ac2-sidecar");
    let clock = ManualClock::new(1_000);
    let body = narinfo(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x",
        "1abc.nar.xz",
        "sha256:deadbeef",
        4096,
    );
    let cap = NonZeroUsize::new(4).unwrap();
    {
        let upstream = FakeUpstream::new(Behavior::Body(body.clone()));
        let cache = NarinfoDiskCache::with_max_entries(
            dir.path(),
            upstream.clone(),
            Arc::new(clock.clone()),
            cap,
        )
        .unwrap();
        for i in 0..4 {
            clock.advance(10);
            let _ = {
                let r = cache.fetch(&StoreHash::new(hash_n(i))).await;
                cache.settled().await;
                r
            }
            .unwrap();
        }
    }

    // Sidecar is compact: a magic line + one install record per live entry.
    let sidecar = std::fs::read_to_string(dir.path().join("index")).unwrap();
    let lines: Vec<&str> = sidecar.lines().collect();
    assert_eq!(lines[0], INDEX_MAGIC, "sidecar magic header");
    assert_eq!(
        lines.len(),
        1 + 4,
        "one compact line per live entry (magic + 4)"
    );

    // Delete every `.nic` body but KEEP the sidecar: a full rescan would now find 0.
    for i in 0..4 {
        std::fs::remove_file(entry_file(&dir, &hash_n(i))).unwrap();
    }
    assert_eq!(
        count_nic(&dir),
        0,
        "all bodies gone; only the sidecar remains"
    );

    // Restart over the same dir (same cap). Install a 5th distinct entry: the book,
    // warmed to 4 from the sidecar, hits 5 > cap and evicts one (phantom) entry.
    let upstream = FakeUpstream::new(Behavior::Body(body));
    let cache2 = NarinfoDiskCache::with_max_entries(
        dir.path(),
        upstream.clone(),
        Arc::new(clock.clone()),
        cap,
    )
    .unwrap();
    clock.advance(10);
    let r = {
        let r = cache2.fetch(&StoreHash::new(hash_n(4))).await;
        cache2.settled().await;
        r
    }
    .unwrap();
    assert_eq!(r.status, 200);

    // The sidecar keeps exactly `cap` (=4) live records: 3 warmed phantoms + the new
    // entry; the next restart compacts it to one line each. A rescan-only restart
    // would have started empty, not evicted, and left magic + 1.
    drop(cache2);
    let sidecar = restart_and_read_index(&dir, &clock, cap);
    assert_eq!(
        sidecar.lines().count(),
        1 + 4,
        "restart warmed 4 from the sidecar, so the 5th install evicted down to the cap"
    );
    // Only the 5th body exists on disk (the phantoms had no bodies to begin with).
    assert_eq!(
        count_nic(&dir),
        1,
        "only the newly-installed body is on disk"
    );
    assert!(
        entry_file(&dir, &hash_n(4)).exists(),
        "the new entry's body"
    );
}

#[tokio::test]
async fn ac2_lowered_cap_on_restart_trims_the_oldest() {
    // A restart with a LOWER cap than the persisted set trims the oldest down to
    // the new cap (honours the configured bound immediately, not lazily).
    let dir = TempDir::new("ac2-trim");
    let clock = ManualClock::new(1_000);
    let body = narinfo(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x",
        "1abc.nar.xz",
        "sha256:deadbeef",
        4096,
    );
    let upstream = FakeUpstream::new(Behavior::Body(body));
    {
        let cache = NarinfoDiskCache::with_max_entries(
            dir.path(),
            upstream.clone(),
            Arc::new(clock.clone()),
            NonZeroUsize::new(6).unwrap(),
        )
        .unwrap();
        for i in 0..6 {
            clock.advance(10);
            let _ = {
                let r = cache.fetch(&StoreHash::new(hash_n(i))).await;
                cache.settled().await;
                r
            }
            .unwrap();
        }
        assert_eq!(count_nic(&dir), 6);
    }

    // Restart with cap=2: the oldest 4 (i=0..4) must be trimmed on load.
    let dead = FakeUpstream::new(Behavior::Missing);
    let _cache = NarinfoDiskCache::with_max_entries(
        dir.path(),
        dead.clone(),
        Arc::new(clock.clone()),
        NonZeroUsize::new(2).unwrap(),
    )
    .unwrap();
    assert_eq!(
        count_nic(&dir),
        2,
        "lowered cap trimmed the persisted set on load"
    );
    for i in 0..4 {
        assert!(!entry_file(&dir, &hash_n(i)).exists(), "oldest {i} trimmed");
    }
    for i in 4..6 {
        assert!(entry_file(&dir, &hash_n(i)).exists(), "newest {i} kept");
    }
}

#[tokio::test]
async fn ac2_restart_recovers_live_set_and_tokens_from_the_log_alone() {
    // Every install appends to the sidecar log; a restart replays it. With every
    // `.nic` deleted a rescan would find nothing, so the exact live set AND each
    // entry's correlation token surviving the restart proves the log carried them.
    let dir = TempDir::new("log-restart");
    let clock = ManualClock::new(1_000);
    let cap = NonZeroUsize::new(10).unwrap();
    let upstream = FakeUpstream::new(Behavior::Missing);
    {
        let cache = NarinfoDiskCache::with_max_entries(
            dir.path(),
            upstream.clone(),
            Arc::new(clock.clone()),
            cap,
        )
        .unwrap();
        for i in 0..6 {
            upstream.set(Behavior::Body(narinfo(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x",
                &format!("tok-{i}.nar.xz"),
                "sha256:deadbeef",
                4096,
            )));
            clock.advance(10);
            let _ = {
                let r = cache.fetch(&StoreHash::new(hash_n(i))).await;
                cache.settled().await;
                r
            }
            .unwrap();
        }
    }
    for i in 0..6 {
        std::fs::remove_file(entry_file(&dir, &hash_n(i))).unwrap();
    }

    let sidecar = restart_and_read_index(&dir, &clock, cap);
    let mut expected = format!("{INDEX_MAGIC}\n");
    for i in 0..6 {
        let fetched_at = 1_000 + 10 * (i as u64 + 1);
        expected.push_str(&format!(
            "+\t{}\t{fetched_at}\ttok-{i}.nar.xz\tdeadbeef.nar\t200\n",
            hash_n(i)
        ));
    }
    assert_eq!(
        sidecar, expected,
        "the restart recovered every entry and token from the log, oldest first"
    );
}

#[tokio::test]
async fn eviction_then_restart_does_not_resurrect_evicted_entries() {
    // Eviction appends a removal record per victim. Restart with a LARGER cap so
    // the startup trim cannot hide a resurrection: only the 3 survivors may load.
    let dir = TempDir::new("log-evict");
    let clock = ManualClock::new(1_000);
    let body = narinfo(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x",
        "1abc.nar.xz",
        "sha256:deadbeef",
        4096,
    );
    {
        let cache = NarinfoDiskCache::with_max_entries(
            dir.path(),
            FakeUpstream::new(Behavior::Body(body)),
            Arc::new(clock.clone()),
            NonZeroUsize::new(3).unwrap(),
        )
        .unwrap();
        for i in 0..5 {
            clock.advance(10);
            let _ = {
                let r = cache.fetch(&StoreHash::new(hash_n(i))).await;
                cache.settled().await;
                r
            }
            .unwrap();
        }
    }
    let log = std::fs::read_to_string(dir.path().join("index")).unwrap();
    for i in 0..2 {
        assert!(
            log.contains(&format!("-\t{}\n", hash_n(i))),
            "eviction of {i} is logged as a removal record"
        );
    }

    let sidecar = restart_and_read_index(&dir, &clock, NonZeroUsize::new(10).unwrap());
    let live: Vec<&str> = sidecar
        .lines()
        .skip(1)
        .map(|line| line.split('\t').nth(1).unwrap())
        .collect();
    let survivors: Vec<String> = (2..5).map(hash_n).collect();
    assert_eq!(
        live, survivors,
        "evicted entries stay evicted across a restart"
    );
    assert_eq!(count_nic(&dir), 3);
}

// =============================================================================
// Raw-rewritten NAR URL correlation across daemon restart
// =============================================================================

/// A compressed upstream file source: serves `compressed` only for `token`, 404
/// for anything else (including any synthetic raw `.nar` URL).
struct FakeUpstreamFiles {
    token: String,
    compressed: Vec<u8>,
}

#[async_trait]
impl NarSource for FakeUpstreamFiles {
    async fn resolve(
        &self,
        key: &NarKey,
        _expected_size: Option<daemon_core::SignedNarSize>,
    ) -> Result<UpstreamResponse, SourceError> {
        let token = match key {
            NarKey::SignedNarHash { upstream_hint, .. } => upstream_hint.as_str(),
            NarKey::UpstreamPath(t) => t.as_str(),
        };
        if token == self.token {
            let mut headers = HeaderMap::new();
            headers.insert(http::header::CONTENT_LENGTH, self.compressed.len().into());
            Ok(UpstreamResponse {
                status: 200,
                headers,
                body: full(self.compressed.clone()),
                source: None,
            })
        } else {
            Ok(UpstreamResponse {
                status: 404,
                headers: HeaderMap::new(),
                body: full(b"not found\n".to_vec()),
                source: None,
            })
        }
    }
}

/// A peer that always declines/fails so fallback to upstream raw decoding runs.
struct FailingPeer;

#[async_trait]
impl NarSource for FailingPeer {
    async fn resolve(
        &self,
        _key: &NarKey,
        _expected_size: Option<daemon_core::SignedNarSize>,
    ) -> Result<UpstreamResponse, SourceError> {
        Err(SourceError::Unreachable("peer unreachable".into()))
    }
}

#[derive(Debug, PartialEq, Eq)]
struct SeenRawRequest {
    hash: String,
    hint: String,
    size: Option<u64>,
    compression: daemon_core::source::NarCompression,
}

/// A peer that only serves correlated raw requests (`SignedNarHash` + `Raw`).
struct RawOnlyPeer {
    hash: String,
    bytes: Vec<u8>,
    seen: Arc<Mutex<Vec<SeenRawRequest>>>,
}

#[async_trait]
impl NarSource for RawOnlyPeer {
    async fn resolve(
        &self,
        key: &NarKey,
        expected_size: Option<daemon_core::SignedNarSize>,
    ) -> Result<UpstreamResponse, SourceError> {
        match key {
            NarKey::SignedNarHash {
                hash,
                upstream_hint,
                transport,
            } if transport.compression == daemon_core::source::NarCompression::Raw => {
                self.seen.lock().unwrap().push(SeenRawRequest {
                    hash: hash.as_str().to_string(),
                    hint: upstream_hint.as_str().to_string(),
                    size: expected_size.map(|size| size.get()),
                    compression: transport.compression,
                });
                if hash.as_str() != self.hash {
                    return Err(SourceError::Unreachable("unknown hash".into()));
                }
                let mut headers = HeaderMap::new();
                headers.insert(http::header::CONTENT_LENGTH, self.bytes.len().into());
                Ok(UpstreamResponse {
                    status: 200,
                    headers,
                    body: full(self.bytes.clone()),
                    source: None,
                })
            }
            _ => Err(SourceError::Unreachable("not a correlated raw key".into())),
        }
    }
}

fn zstd_narinfo(store_path: &str, token: &str, raw_bytes: &[u8]) -> (String, String, Vec<u8>) {
    let nar_hash = daemon_core::NarHashKey::from_raw_nar(raw_bytes).to_string();
    let digest = nar_hash.strip_prefix("sha256:").unwrap().to_string();
    let raw_token = format!("{digest}.nar");
    let body = format!(
        "StorePath: /nix/store/{store_path}\n\
         URL: nar/{token}\n\
         Compression: zstd\n\
         FileHash: sha256:0000000000000000000000000000000000000000000000000000\n\
         FileSize: 100\n\
         NarHash: {nar_hash}\n\
         NarSize: {}\n\
         References: \n\
         Sig: cache.nixos.org-1:AAAA==\n",
        raw_bytes.len()
    )
    .into_bytes();
    (nar_hash, raw_token, body)
}

#[tokio::test]
async fn raw_rewritten_nar_url_correlates_to_peer_after_restart() {
    let dir = TempDir::new("raw-rewrite-restart-peer");
    let clock = Arc::new(ManualClock::new(1_000));
    let raw_bytes: Vec<u8> = (0..8192u32).map(|i| (i % 251) as u8).collect();
    let (nar_hash, raw_token, upstream_body) = zstd_narinfo(
        &format!("{HASH}-pkg"),
        "orig-compressed.nar.zst",
        &raw_bytes,
    );

    // Process 1: daemon rewrites the compressed upstream narinfo to raw and caches
    // the verbatim upstream narinfo on disk.
    {
        let upstream = FakeUpstream::new(Behavior::Body(upstream_body.clone()));
        let cache = Arc::new(NarinfoDiskCache::new(dir.path(), upstream, clock.clone()).unwrap());
        let app = Arc::new(App {
            narinfo: cache.clone(),
            nar: Arc::new(FailingPeer),
            passthrough: Arc::new(Dead),
            cache_info: CacheInfo::default(),
            catalog: Arc::new(NarCatalog::new()),
            upstream_label: "test-upstream".to_string(),
            nar_url_base: None,
            correlation: cache.clone(),
            raw_serve: Arc::new(daemon_core::AllowlistRawServe::new([nar_hash.clone()])),
            public_allowlist: Arc::new(daemon_core::PublicNarAllowlist::disabled()),
            post_fetch_announce: None,
        });
        let (addr, _d) = common::spawn_app(app).await;
        let r = common::get(addr, &format!("/{HASH}.narinfo")).await;
        assert_eq!(r.status, Some(200));
        let text = String::from_utf8(r.body).unwrap();
        assert!(
            text.contains(&format!("URL: nar/{raw_token}")),
            "process 1 handed out the rewritten raw URL: {text}"
        );
        assert!(text.contains("Compression: none"));
        cache.settled().await;
    }

    // Process 2 (restart): fresh empty in-memory catalog, same disk cache dir.
    // Warm Nix skips `.narinfo` and requests ONLY the previously handed-out raw URL.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let cache2 = Arc::new(
        NarinfoDiskCache::new(
            dir.path(),
            FakeUpstream::new(Behavior::Missing),
            clock.clone(),
        )
        .unwrap(),
    );
    let app = Arc::new(App {
        narinfo: cache2.clone(),
        nar: Arc::new(RawOnlyPeer {
            hash: nar_hash.clone(),
            bytes: raw_bytes.clone(),
            seen: seen.clone(),
        }),
        passthrough: Arc::new(Dead),
        cache_info: CacheInfo::default(),
        catalog: Arc::new(NarCatalog::new()),
        upstream_label: "test-upstream".to_string(),
        nar_url_base: None,
        correlation: cache2.clone(),
        raw_serve: Arc::new(daemon_core::AllowlistRawServe::new([nar_hash.clone()])),
        public_allowlist: Arc::new(daemon_core::PublicNarAllowlist::disabled()),
        post_fetch_announce: None,
    });
    let (addr, _d) = common::spawn_app(app).await;
    let r = common::get(addr, &format!("/nar/{raw_token}")).await;
    assert_eq!(
        r.status,
        Some(200),
        "raw URL handed out before restart must correlate to peer after restart"
    );
    assert_eq!(r.body, raw_bytes);
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[SeenRawRequest {
            hash: nar_hash,
            hint: raw_token,
            size: Some(raw_bytes.len() as u64),
            compression: daemon_core::source::NarCompression::Raw,
        }]
    );
}

#[tokio::test]
async fn raw_rewritten_nar_url_falls_back_to_upstream_without_404_after_restart() {
    let dir = TempDir::new("raw-rewrite-restart-fallback");
    let clock = Arc::new(ManualClock::new(1_000));
    let raw_bytes: Vec<u8> = (0..16_384u32).map(|i| (i % 241) as u8).collect();
    let compressed = zstd::stream::encode_all(&raw_bytes[..], 1).unwrap();
    let compressed_token = "orig-compressed.nar.zst";
    let (nar_hash, raw_token, upstream_body) =
        zstd_narinfo(&format!("{HASH}-app"), compressed_token, &raw_bytes);

    // Process 1: serve rewritten raw narinfo; upstream's verbatim narinfo lands on disk.
    {
        let upstream = FakeUpstream::new(Behavior::Body(upstream_body.clone()));
        let cache = Arc::new(NarinfoDiskCache::new(dir.path(), upstream, clock.clone()).unwrap());
        let app = Arc::new(App {
            narinfo: cache.clone(),
            nar: Arc::new(FailingPeer),
            passthrough: Arc::new(Dead),
            cache_info: CacheInfo::default(),
            catalog: Arc::new(NarCatalog::new()),
            upstream_label: "test-upstream".to_string(),
            nar_url_base: None,
            correlation: cache.clone(),
            raw_serve: Arc::new(daemon_core::AllowlistRawServe::new([nar_hash.clone()])),
            public_allowlist: Arc::new(daemon_core::PublicNarAllowlist::disabled()),
            post_fetch_announce: None,
        });
        let (addr, _d) = common::spawn_app(app).await;
        let r = common::get(addr, &format!("/{HASH}.narinfo")).await;
        assert_eq!(r.status, Some(200));
        cache.settled().await;
    }

    // Process 2 (restart): fresh empty catalog, same cache dir, peer declines/fails.
    // Upstream has ONLY the compressed file (404 on the synthetic raw URL).
    // Production wiring: FallbackNarSource(BoundedRawPeer(peer, raw_fallback), raw_fallback).
    let upstream_narinfo = FakeUpstream::new(Behavior::Body(upstream_body));
    let upstream_files = Arc::new(FakeUpstreamFiles {
        token: compressed_token.to_string(),
        compressed,
    });
    let cache2 = Arc::new(
        NarinfoDiskCache::new(dir.path(), upstream_narinfo.clone(), clock.clone()).unwrap(),
    );
    let catalog2 = Arc::new(NarCatalog::new());
    let raw_fallback = Arc::new(daemon_core::raw_fallback::UpstreamRawNar::new(
        upstream_narinfo,
        upstream_files.clone(),
        catalog2.clone(),
        upstream_files,
    ));
    let bounded_peer = Arc::new(daemon_core::raw_fallback::BoundedRawPeer::new(
        Arc::new(FailingPeer),
        raw_fallback.clone(),
    ));
    let nar = Arc::new(daemon_core::FallbackNarSource::new(
        bounded_peer,
        raw_fallback,
    ));
    let app = Arc::new(App {
        narinfo: cache2.clone(),
        nar,
        passthrough: Arc::new(Dead),
        cache_info: CacheInfo::default(),
        catalog: catalog2,
        upstream_label: "test-upstream".to_string(),
        nar_url_base: None,
        correlation: cache2.clone(),
        raw_serve: Arc::new(daemon_core::AllowlistRawServe::new([nar_hash])),
        public_allowlist: Arc::new(daemon_core::PublicNarAllowlist::disabled()),
        post_fetch_announce: None,
    });
    let (addr, _d) = common::spawn_app(app).await;
    let r = common::get(addr, &format!("/nar/{raw_token}")).await;
    assert_eq!(
        r.status,
        Some(200),
        "when peer is unusable after restart, raw URL must decode from upstream instead of 404"
    );
    assert_eq!(r.body, raw_bytes);
}
