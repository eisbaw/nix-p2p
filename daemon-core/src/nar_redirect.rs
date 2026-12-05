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

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use http::HeaderMap;

use crate::body::empty;
use crate::source::{NarCompression, NarKey, NarSource, SourceError, UpstreamResponse};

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
}

impl UpstreamNarRedirect {
    /// `base` is the upstream as Nix can reach it, e.g. `https://cache.nixos.org`.
    pub fn new(base: impl Into<String>, proxy: Arc<dyn NarSource>) -> Self {
        let base = base.into().trim_end_matches('/').to_string();
        Self { base, proxy }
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
