//! Answer the NARs the daemon sends upstream with a redirect to the upstream file
//! (TASK-352), instead of proxying their bytes.
//!
//! Wraps the upstream [`NarSource`] behind the p2p source. For a key no peer may serve
//! (its narinfo went out as upstream's own, compressed; or the token is uncorrelated), the
//! proxy would fetch exactly `<upstream>/nar/<token>` and copy it through. Here Nix gets a
//! `302` to that same URL and fetches it itself, so the daemon does no TLS or copy work for
//! those bytes. The redirect never changes which file Nix receives, only who carries it.
//!
//! A raw key (`Compression: none`) is NOT redirected: it reaches here only after a peer
//! miss, and its URL (`nar/<narhash>.nar`) names an upstream file only if the upstream
//! publishes uncompressed NARs, which the daemon cannot tell from a LAN-signed narinfo.
//! It keeps the proxy path.
//!
//! Nix (2.34, `nixos/nar-redirect-vm-test.nix`) follows the redirect; a 404 at the target
//! falls back to the next substituter at once, an unreachable target after its download
//! retries, as for any substituter error.
//!
//! ## Upstream bandwidth sampling
//!
//! The peer-or-upstream rule ([`peer_fabric::transfer_stats::peer_known_slower`]) needs the
//! upstream's bandwidth, which the daemon only learns from bodies it carries. So when the
//! upstream sample is missing or older than [`UPSTREAM_SAMPLE_STALE_AFTER`], ONE NAR that no
//! usable LAN peer holds and that is big enough to measure ([`BULK_SAMPLE_BYTES`] on the
//! wire) is proxied instead of redirected (owner 2026-12-05: no probe, no extra upstream
//! bytes: that NAR comes from the upstream either way). The caller's
//! [`crate::discovery::FallbackNarSource`] records the transfer; link memory persists it.
//! A NAR a peer may hold is never proxied to measure.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use http::HeaderMap;
use peer_fabric::transfer_stats::{BULK_SAMPLE_BYTES, TransferStats};

use crate::body::empty;
use crate::claim::NarHashKey;
use crate::source::{NarCompression, NarKey, NarSource, SourceError, UpstreamResponse};

/// An upstream bandwidth sample older than this is stale and may be renewed. Long against a
/// closure (minutes), short against how fast a home or office uplink changes character.
pub const UPSTREAM_SAMPLE_STALE_AFTER: Duration = Duration::from_secs(10 * 60);
/// A sampling proxy that yields no sample by then (failed, aborted, slow) lets another NAR
/// try; until then other NARs are redirected, so a burst proxies one, not all.
pub const SAMPLE_CLAIM_TIMEOUT: Duration = Duration::from_secs(60);

/// Proxy this NAR to measure the upstream? `usable_holders` is the number of usable LAN
/// peers listing it, `None` when that is unknown (a peer may hold it); `wire_bytes` is its
/// upstream FileSize.
pub fn sample_this_nar(
    sample_age: Option<Duration>,
    claim_age: Option<Duration>,
    usable_holders: Option<usize>,
    wire_bytes: u64,
) -> bool {
    sampling_open(sample_age, claim_age)
        && usable_holders == Some(0)
        && wire_bytes >= BULK_SAMPLE_BYTES
}

/// The part of [`sample_this_nar`] that needs nothing about the NAR: the sample is missing
/// or stale and no other sample is claimed. False nearly always, so it is checked first.
pub fn sampling_open(sample_age: Option<Duration>, claim_age: Option<Duration>) -> bool {
    let stale = sample_age.is_none_or(|age| age >= UPSTREAM_SAMPLE_STALE_AFTER);
    let unclaimed = claim_age.is_none_or(|age| age >= SAMPLE_CLAIM_TIMEOUT);
    stale && unclaimed
}

/// Usable LAN holders of a NAR (raw sha256 NarHash), `None` when unknown.
pub type UsableHolders = Arc<dyn Fn(&[u8; 32]) -> Option<usize> + Send + Sync>;

struct Sampling {
    stats: &'static TransferStats,
    holders: UsableHolders,
    /// When a NAR was last proxied to sample; the only state the sampling keeps.
    claimed_at: Mutex<Option<Instant>>,
}

impl Sampling {
    /// Claim this NAR for a sample if [`sample_this_nar`] says so. Decided and claimed under
    /// one lock, so concurrent requests cannot both claim. Runs on every redirected NAR, so
    /// the per-NAR lookups (wire size, holders: several fabric locks) happen only while
    /// [`sampling_open`].
    fn claim(&self, key: &NarKey, expected_size: Option<u64>) -> bool {
        let (NarKey::SignedNarHash { hash, .. }, Some(nar_size)) = (key, expected_size) else {
            return false;
        };
        let mut claimed_at = self.claimed_at.lock().expect("sampling claim poisoned");
        let sample_age = self.stats.upstream_bulk_sample_age();
        let claim_age = claimed_at.map(|at| at.elapsed());
        if !sampling_open(sample_age, claim_age) {
            return false;
        }
        let Ok(nar_hash) = NarHashKey::try_from(hash) else {
            return false;
        };
        let wire_bytes = self
            .stats
            .upstream_wire_bytes(nar_hash.as_bytes(), nar_size);
        let holders = (self.holders)(nar_hash.as_bytes());
        let take = sample_this_nar(sample_age, claim_age, holders, wire_bytes);
        if take {
            *claimed_at = Some(Instant::now());
        }
        take
    }
}

/// The upstream URL a NAR request for `key` would be proxied from without asking a peer,
/// or `None` when the request must keep the proxy path. `base` has no trailing slash.
pub fn redirect_location(base: &str, key: &NarKey) -> Option<String> {
    let token = match key {
        NarKey::UpstreamPath(token) => token,
        NarKey::SignedNarHash { transport, .. } if transport.compression == NarCompression::Raw => {
            return None;
        }
        NarKey::SignedNarHash { upstream_hint, .. } => upstream_hint,
    };
    Some(format!("{base}/nar/{}", token.as_str()))
}

/// A [`NarSource`] answering upstream-bound NAR keys with a `302` to the upstream file and
/// delegating every other key to `proxy`.
pub struct UpstreamNarRedirect {
    base: String,
    proxy: Arc<dyn NarSource>,
    sampling: Option<Sampling>,
}

impl UpstreamNarRedirect {
    /// `base` is the upstream as Nix can reach it, e.g. `https://cache.nixos.org`.
    pub fn new(base: impl Into<String>, proxy: Arc<dyn NarSource>) -> Self {
        let base = base.into().trim_end_matches('/').to_string();
        Self {
            base,
            proxy,
            sampling: None,
        }
    }

    /// Proxy one NAR no peer holds when the upstream sample in `stats` is stale (module
    /// docs). `holders` answers how many usable LAN peers list a NarHash.
    pub fn with_upstream_sampling(
        mut self,
        stats: &'static TransferStats,
        holders: UsableHolders,
    ) -> Self {
        self.sampling = Some(Sampling {
            stats,
            holders,
            claimed_at: Mutex::new(None),
        });
        self
    }
}

fn found(location: &str) -> Option<UpstreamResponse> {
    let mut headers = HeaderMap::new();
    headers.insert(http::header::LOCATION, location.parse().ok()?);
    headers.insert(http::header::CONTENT_LENGTH, 0.into());
    Some(UpstreamResponse {
        status: 302,
        headers,
        body: empty(),
    })
}

#[async_trait]
impl NarSource for UpstreamNarRedirect {
    async fn resolve(
        &self,
        key: &NarKey,
        expected_size: Option<u64>,
    ) -> Result<UpstreamResponse, SourceError> {
        self.resolve_within(key, expected_size, None).await
    }

    async fn resolve_within(
        &self,
        key: &NarKey,
        expected_size: Option<u64>,
        budget: Option<Duration>,
    ) -> Result<UpstreamResponse, SourceError> {
        if let Some(location) = redirect_location(&self.base, key) {
            if self
                .sampling
                .as_ref()
                .is_some_and(|s| s.claim(key, expected_size))
            {
                println!("daemon: proxying NAR to sample the upstream bandwidth url={location}");
                return self.proxy.resolve_within(key, expected_size, budget).await;
            }
            match found(&location) {
                Some(response) => {
                    println!("daemon: redirected NAR to upstream location={location}");
                    return Ok(response);
                }
                None => eprintln!(
                    "daemon: NAR location {location:?} is not a valid header value; proxying"
                ),
            }
        }
        self.proxy.resolve_within(key, expected_size, budget).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicUsize, Ordering};

    use bytes::Bytes;
    use http_body_util::{BodyExt, Full};

    use crate::discovery::FallbackNarSource;
    use crate::source::{NarHash, NarPathToken, NarinfoTransport};

    const BASE: &str = "https://cache.example";
    const TOKEN: &str = "1abcdq.nar.xz";

    fn signed(compression: NarCompression, token: &str) -> NarKey {
        NarKey::SignedNarHash {
            hash: NarHash::new("sha256:1abc"),
            upstream_hint: NarPathToken::new(token),
            transport: NarinfoTransport { compression },
        }
    }

    /// Serves `body` with a 200, counting calls.
    struct Serves {
        body: &'static [u8],
        calls: AtomicUsize,
    }

    impl Serves {
        fn new(body: &'static [u8]) -> Arc<Self> {
            Arc::new(Self {
                body,
                calls: AtomicUsize::new(0),
            })
        }
    }

    #[async_trait]
    impl NarSource for Serves {
        async fn resolve(
            &self,
            _: &NarKey,
            _: Option<u64>,
        ) -> Result<UpstreamResponse, SourceError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(UpstreamResponse {
                status: 200,
                headers: HeaderMap::new(),
                body: Full::new(Bytes::from_static(self.body))
                    .map_err(|never| match never {})
                    .boxed(),
            })
        }
    }

    /// A p2p primary that, like `PeerFabricNarSource`, serves only raw keys.
    struct RawOnlyPeer(Option<&'static [u8]>);

    #[async_trait]
    impl NarSource for RawOnlyPeer {
        async fn resolve(
            &self,
            key: &NarKey,
            _: Option<u64>,
        ) -> Result<UpstreamResponse, SourceError> {
            match (key, self.0) {
                (NarKey::SignedNarHash { transport, .. }, Some(body))
                    if transport.compression == NarCompression::Raw =>
                {
                    Ok(UpstreamResponse {
                        status: 200,
                        headers: HeaderMap::new(),
                        body: Full::new(Bytes::from_static(body))
                            .map_err(|never| match never {})
                            .boxed(),
                    })
                }
                _ => Err(SourceError::Unreachable("no peer".to_string())),
            }
        }
    }

    async fn status_location_body(response: UpstreamResponse) -> (u16, Option<String>, Vec<u8>) {
        let location = response
            .headers
            .get(http::header::LOCATION)
            .map(|v| v.to_str().unwrap().to_string());
        let body = response.body.collect().await.unwrap().to_bytes().to_vec();
        (response.status, location, body)
    }

    // ---- upstream bandwidth sampling ----

    const BIG: u64 = 4 * BULK_SAMPLE_BYTES;
    const MIN: Duration = Duration::from_secs(60);

    #[test]
    fn sample_rule() {
        let take = |age, claim, holders, bytes| sample_this_nar(age, claim, holders, bytes);
        assert!(take(None, None, Some(0), BIG), "no sample, no holder, big");
        assert!(take(Some(11 * MIN), None, Some(0), BIG), "stale sample");
        assert!(!take(Some(MIN), None, Some(0), BIG), "fresh sample");
        assert!(!take(None, None, Some(1), BIG), "a usable holder");
        assert!(
            !take(None, None, None, BIG),
            "holders unknown: a peer may hold it"
        );
        assert!(
            !take(None, None, Some(0), BULK_SAMPLE_BYTES - 1),
            "too small to measure"
        );
        assert!(
            !take(None, Some(Duration::from_secs(5)), Some(0), BIG),
            "already claimed"
        );
        assert!(take(None, Some(2 * MIN), Some(0), BIG), "claim timed out");
    }

    /// A canonical NarHash (all-zero digest), so the sampler can key on it.
    fn canonical(compression: NarCompression) -> NarKey {
        NarKey::SignedNarHash {
            hash: NarHash::new(format!("sha256:{}", "0".repeat(52))),
            upstream_hint: NarPathToken::new(TOKEN),
            transport: NarinfoTransport { compression },
        }
    }

    fn sampling(
        proxy: Arc<Serves>,
        stats: &'static TransferStats,
        holders: Option<usize>,
    ) -> UpstreamNarRedirect {
        UpstreamNarRedirect::new(BASE, proxy)
            .with_upstream_sampling(stats, Arc::new(move |_| holders))
    }

    /// Like [`sampling`], also returning how often the holders were looked up.
    fn counting_sampling(
        proxy: Arc<Serves>,
        stats: &'static TransferStats,
        holders: Option<usize>,
    ) -> (UpstreamNarRedirect, Arc<AtomicUsize>) {
        let lookups = Arc::new(AtomicUsize::new(0));
        let counted = lookups.clone();
        let redirect = UpstreamNarRedirect::new(BASE, proxy).with_upstream_sampling(
            stats,
            Arc::new(move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
                holders
            }),
        );
        (redirect, lookups)
    }

    fn fresh_upstream_sample(stats: &TransferStats) {
        stats.record(
            peer_fabric::transfer_stats::UPSTREAM,
            peer_fabric::transfer_stats::Sample {
                ttfb_ms: 50,
                bytes: BIG,
                total_ms: 300,
            },
        );
    }

    fn empty_stats() -> &'static TransferStats {
        Box::leak(Box::new(TransferStats::new()))
    }

    fn big_body() -> &'static [u8] {
        Box::leak(vec![0u8; BIG as usize].into_boxed_slice())
    }

    // These tests call the redirect directly, not through FallbackNarSource: that records
    // proxied bodies into the process-global TransferStats, which other tests read.

    #[tokio::test]
    async fn no_sample_no_holder_big_nar_is_proxied_once_then_the_claim_holds() {
        let stats = empty_stats();
        let proxy = Serves::new(big_body());
        let redirect = sampling(proxy.clone(), stats, Some(0));
        let key = canonical(NarCompression::Compressed);
        let response = redirect.resolve(&key, Some(BIG)).await.unwrap();
        let (status, location, body) = status_location_body(response).await;
        assert_eq!((status, location, body.len() as u64), (200, None, BIG));
        assert_eq!(proxy.calls.load(Ordering::SeqCst), 1);
        // No sample reached `stats`, so only the claim redirects the next NAR.
        assert_eq!(stats.upstream_bulk_sample_age(), None);
        let next = redirect.resolve(&key, Some(BIG)).await.unwrap();
        assert_eq!(next.status, 302);
        assert_eq!(proxy.calls.load(Ordering::SeqCst), 1);
        // A claim that yielded no sample within its timeout lets another NAR try.
        let sampler = redirect.sampling.as_ref().unwrap();
        *sampler.claimed_at.lock().unwrap() = Some(Instant::now() - SAMPLE_CLAIM_TIMEOUT);
        let retry = redirect.resolve(&key, Some(BIG)).await.unwrap();
        assert_eq!(retry.status, 200);
        assert_eq!(proxy.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_fresh_sample_means_redirect() {
        let stats = empty_stats();
        fresh_upstream_sample(stats);
        let proxy = Serves::new(big_body());
        let redirect = sampling(proxy.clone(), stats, Some(0));
        let response = redirect
            .resolve(&canonical(NarCompression::Compressed), Some(BIG))
            .await
            .unwrap();
        assert_eq!(response.status, 302);
        assert_eq!(proxy.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn holders_are_not_looked_up_while_sampling_is_closed() {
        let key = canonical(NarCompression::Compressed);
        // A fresh sample.
        let stats = empty_stats();
        fresh_upstream_sample(stats);
        let (redirect, lookups) = counting_sampling(Serves::new(big_body()), stats, Some(0));
        assert_eq!(redirect.resolve(&key, Some(BIG)).await.unwrap().status, 302);
        assert_eq!(lookups.load(Ordering::SeqCst), 0, "fresh sample");
        // A pending claim: the first NAR looks up and claims, the next does not look up.
        let (redirect, lookups) =
            counting_sampling(Serves::new(big_body()), empty_stats(), Some(0));
        assert_eq!(redirect.resolve(&key, Some(BIG)).await.unwrap().status, 200);
        assert_eq!(lookups.load(Ordering::SeqCst), 1);
        assert_eq!(redirect.resolve(&key, Some(BIG)).await.unwrap().status, 302);
        assert_eq!(lookups.load(Ordering::SeqCst), 1, "claim pending");
    }

    #[tokio::test]
    async fn a_small_nar_is_redirected() {
        let proxy = Serves::new(b"small");
        let redirect = sampling(proxy.clone(), empty_stats(), Some(0));
        let response = redirect
            .resolve(
                &canonical(NarCompression::Compressed),
                Some(BULK_SAMPLE_BYTES - 1),
            )
            .await
            .unwrap();
        assert_eq!(response.status, 302);
        assert_eq!(proxy.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn with_a_holder_the_nar_is_never_proxied_to_measure() {
        // Upstream-bound (passthrough) NAR whose path a peer lists: redirect, no proxy.
        let proxy = Serves::new(big_body());
        let redirect = sampling(proxy.clone(), empty_stats(), Some(1));
        let response = redirect
            .resolve(&canonical(NarCompression::Compressed), Some(BIG))
            .await
            .unwrap();
        assert_eq!(response.status, 302);
        assert_eq!(proxy.calls.load(Ordering::SeqCst), 0);
        // A raw NAR the peer serves is untouched by the sampler.
        let chain = FallbackNarSource::new(
            Arc::new(RawOnlyPeer(Some(b"raw nar from the peer"))),
            Arc::new(sampling(proxy.clone(), empty_stats(), Some(1))),
        );
        let response = chain
            .resolve(&canonical(NarCompression::Raw), Some(21))
            .await
            .unwrap();
        let (status, _, body) = status_location_body(response).await;
        assert_eq!(
            (status, body.as_slice()),
            (200, &b"raw nar from the peer"[..])
        );
        assert_eq!(proxy.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn location_is_exactly_the_upstream_file() {
        let want = Some(format!("{BASE}/nar/{TOKEN}"));
        assert_eq!(
            redirect_location(BASE, &signed(NarCompression::Compressed, TOKEN)),
            want
        );
        assert_eq!(
            redirect_location(BASE, &signed(NarCompression::Unknown, TOKEN)),
            want
        );
        // Uncorrelated (e.g. after a restart): the proxy would fetch this same URL.
        assert_eq!(
            redirect_location(BASE, &NarKey::UpstreamPath(NarPathToken::new(TOKEN))),
            want
        );
        // A raw URL is not known to exist upstream: no redirect.
        assert_eq!(
            redirect_location(BASE, &signed(NarCompression::Raw, "1abc.nar")),
            None
        );
    }

    #[test]
    fn a_trailing_slash_in_the_base_is_not_doubled() {
        let redirect = UpstreamNarRedirect::new(format!("{BASE}/"), Serves::new(b""));
        assert_eq!(redirect.base, BASE);
    }

    #[tokio::test]
    async fn an_upstream_decision_is_a_redirect_and_fetches_nothing() {
        let proxy = Serves::new(b"compressed bytes");
        let redirect = UpstreamNarRedirect::new(BASE, proxy.clone());
        let response = redirect
            .resolve(&signed(NarCompression::Compressed, TOKEN), Some(4096))
            .await
            .unwrap();
        let (status, location, body) = status_location_body(response).await;
        assert_eq!(status, 302);
        assert_eq!(
            location.as_deref(),
            Some(format!("{BASE}/nar/{TOKEN}").as_str())
        );
        assert!(body.is_empty());
        assert_eq!(
            proxy.calls.load(Ordering::SeqCst),
            0,
            "the upstream was fetched"
        );
    }

    #[tokio::test]
    async fn a_raw_key_after_a_peer_miss_keeps_the_proxy() {
        let proxy = Serves::new(b"proxied");
        let chain = FallbackNarSource::new(
            Arc::new(RawOnlyPeer(None)),
            Arc::new(UpstreamNarRedirect::new(BASE, proxy.clone())),
        );
        let response = chain
            .resolve(&signed(NarCompression::Raw, "1abc.nar"), Some(7))
            .await
            .unwrap();
        let (status, location, body) = status_location_body(response).await;
        assert_eq!((status, location, body), (200, None, b"proxied".to_vec()));
        assert_eq!(proxy.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_peer_win_is_served_bytes_not_a_redirect() {
        let proxy = Serves::new(b"upstream");
        let chain = FallbackNarSource::new(
            Arc::new(RawOnlyPeer(Some(b"raw nar from the peer"))),
            Arc::new(UpstreamNarRedirect::new(BASE, proxy.clone())),
        );
        let response = chain
            .resolve(&signed(NarCompression::Raw, "1abc.nar"), Some(21))
            .await
            .unwrap();
        let (status, location, body) = status_location_body(response).await;
        assert_eq!((status, location), (200, None));
        assert_eq!(body, b"raw nar from the peer");
        assert_eq!(proxy.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_passthrough_narinfo_nar_through_the_chain_is_a_redirect() {
        let proxy = Serves::new(b"upstream");
        let chain = FallbackNarSource::new(
            Arc::new(RawOnlyPeer(Some(b"never"))),
            Arc::new(UpstreamNarRedirect::new(BASE, proxy.clone())),
        );
        let response = chain
            .resolve(&signed(NarCompression::Compressed, TOKEN), None)
            .await
            .unwrap();
        let (status, location, _) = status_location_body(response).await;
        assert_eq!(status, 302);
        assert_eq!(location, Some(format!("{BASE}/nar/{TOKEN}")));
        assert_eq!(proxy.calls.load(Ordering::SeqCst), 0);
    }
}
