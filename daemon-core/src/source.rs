//! The capability seams the whole daemon grows behind.
//!
//! Two capability traits, each with one `UpstreamHttp` impl in wave 1:
//!   * [`NarinfoSource`] - narinfo lookup (upstream HTTP now; disk cache in
//!     task-8; p2p relay in v2).
//!   * [`NarSource`] - resolve a NAR *by content identity* to a verified byte
//!     stream (upstream HTTP now; iroh whole-blob in v2).
//!
//! Load-bearing shape (codex NO-GO on the first task-4 cut - fixed here):
//! [`NarSource::resolve`] takes a [`NarKey`] + an expected-size bound, NEVER a
//! URL. `NarKey` is a TYPED enum, not an erased string, so the value crossing
//! the seam declares what it is:
//!   * [`NarKey::SignedNarHash`] - the signed `NarHash` from the narinfo. THIS
//!     is the wave-2 p2p lookup key (a claims index / DHT resolves a NAR by its
//!     signed NarHash, with no upstream URL). It is the identity that flows on
//!     the NORMAL request path.
//!   * [`NarKey::UpstreamPath`] - the raw `nar/`-relative URL token
//!     (FileHash/compression-derived, NOT a signed hash). A degenerate wave-1
//!     fallback used ONLY when the daemon never saw the narinfo this lifetime
//!     (cold start; Nix's 30-day narinfo cache skipped the GET - PRD risk 2).
//!
//! How the signed NarHash reaches the seam (the PRD "learn NarHash at narinfo
//! time" design, minimal form): when a narinfo passes through, the server records
//! `url-token -> (signed NarHash, NarSize)` in an in-memory [`crate::catalog`].
//! When `GET /nar/<token>` then arrives, the server looks the token up and, on a
//! hit, resolves via `SignedNarHash { hash, upstream_hint }` where `upstream_hint`
//! is the EXACT requested token (not derived from the hash - see the variant
//! docs for why that would corrupt bytes). So the normal path carries the signed
//! hash AND the precise transport token, non-lossily. `UpstreamHttp` fetches the
//! token verbatim (it needs no catalog); a wave-2 `IrohNarSource` resolves by
//! `hash` and ignores `upstream_hint`. No serving-layer change is needed for that
//! swap. `tests/nar_source_seam.rs` proves a fake p2p source keyed purely on
//! NarHash (zero URL knowledge) resolves the normal path and rejects the
//! fallback; `tests/nar_hash_collision.rs` proves S1 byte-identity holds when two
//! narinfos share a NarHash but differ in compression/token.
//!
//! [`RawUpstream`] is deliberately NOT a capability seam: it is the wave-1
//! transparent-proxy passthrough for path kinds that are neither narinfo nor
//! NAR (`log/*`, `*.ls`, `debuginfo/*`). It is a trait only so that all HTTP
//! client code stays confined to `upstream.rs` (AC#5). A pure-p2p wave-2 daemon
//! may not passthrough arbitrary paths at all; this trait can then go away
//! without touching the two capability seams.

use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http::HeaderMap;
use http_body_util::combinators::BoxBody;
use peer_fabric::SignedNarSize;

/// Streaming body type shared by upstream responses and client responses.
///
/// Boxed so a 110 MiB NAR never sits whole in memory, and so a fake source and
/// the real client return the *same* type - the seam is only honest if both
/// sides of the swap are interchangeable at the type level.
pub type NarBody = BoxBody<Bytes, std::io::Error>;

/// The `<hash>` component of a `<hash>.narinfo` request target.
///
/// An opaque store-path hash to the serving layer; only `UpstreamHttp` turns it
/// into an upstream URL (`/<hash>.narinfo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreHash(String);

impl StoreHash {
    pub fn new(value: impl Into<String>) -> Self {
        StoreHash(value.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The signed `NarHash` of a NAR (e.g. `sha256:1b2c...`), verbatim from the
/// narinfo's `NarHash:` field.
///
/// This is the trust-anchored content identity: the value Nix signs, the value a
/// wave-2 claims index / DHT keys on, and the value the client re-verifies. It is
/// NOT the URL token (that is [`NarPathToken`], FileHash-derived and rewritten
/// away in wave 2). Kept as a distinct newtype so the two can never be confused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NarHash(String);

impl NarHash {
    pub fn new(value: impl Into<String>) -> Self {
        NarHash(value.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The `nar/`-relative URL path token as it appears on the wire (e.g.
/// `1abc...nar.xz`, WITH any compression suffix). FileHash-derived for
/// cache.nixos.org; a transport detail, NOT a signed hash. Only meaningful to an
/// HTTP upstream, which is why a p2p source rejects it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NarPathToken(String);

impl NarPathToken {
    pub fn new(value: impl Into<String>) -> Self {
        NarPathToken(value.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The narinfo `Compression:` field, AUTHORITATIVE for whether the file the
/// narinfo's `URL:` points at is the raw NAR or a compressed archive (TASK-25).
///
/// CARRIED LESSON (the 6th NarSize-vs-FileSize recurrence): this is NOT derivable
/// from the URL SUFFIX. A spec-valid narinfo may be `URL: nar/x.nar` +
/// `Compression: xz` - the `.nar` suffix says "raw" but the archive is xz. Only the
/// `Compression` field says what the served bytes ACTUALLY are, so the HTTP-delivery
/// size abort keys on THIS, never the suffix. `xz`/`zstd` here are Nix ARCHIVE
/// codings, distinct from an HTTP `Content-Encoding` (a separate transform the HTTP
/// layer may add on top).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NarCompression {
    /// `Compression: none` - the served file IS the raw NAR (FileSize == NarSize),
    /// so the signed NarSize is a like-for-like bound on the on-wire body.
    Raw,
    /// Any other coding (`xz`, `zstd`, ...): the served file is a COMPRESSED archive
    /// (unit FileSize), for which the uncompressed NarSize is the WRONG bound.
    Compressed,
    /// Not correlated / not stated (cold-start `UpstreamPath`, passthrough, a
    /// malformed or duplicated `Compression` line). Treated as NOT raw so the
    /// uncompressed NarSize is NEVER applied to the on-wire body - fail-safe.
    #[default]
    Unknown,
}

/// The UNSIGNED narinfo TRANSPORT descriptor a correlated NAR request carries so
/// the HTTP-delivery path can bound the ON-WIRE body in the RIGHT unit (TASK-25).
/// The SIGNED NarSize crosses separately (`expected_size`); this says what the
/// on-wire bytes ACTUALLY are, so a compressed body is never bounded by NarSize.
///
/// Deliberately carries ONLY `Compression` - the authoritative raw-vs-compressed
/// signal the cap needs. The narinfo `FileSize` is NOT carried: it is UNSIGNED, comes
/// from a DIFFERENT response than the NAR body, and the CLIENT (nix) is the arbiter of
/// FileHash/FileSize - so it has no valid daemon-side use as a transfer cap (enforcing
/// it would abort a transfer the NAR's own Content-Length permits; see
/// `tests/nar_hash_collision`). The on-wire `Content-Length` is the compressed bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NarinfoTransport {
    /// The narinfo `Compression:` - authoritative raw-vs-compressed (see [`NarCompression`]).
    pub compression: NarCompression,
}

/// The identity a NAR request carries across the seam. A TYPED enum, not an
/// erased string, so the source can dispatch on what the value actually is (the
/// erasure codex flagged in the first cut).
///
/// The variant is the seam's honesty: `SignedNarHash` is the normal, correlated
/// path (the wave-2 p2p key); `UpstreamPath` is the wave-1 cold-start fallback
/// that only an HTTP upstream can resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NarKey {
    /// Correlated at narinfo time. Carries BOTH the trust anchor and the exact
    /// transport token, because the two are NOT interchangeable:
    SignedNarHash {
        /// The signed NarHash - trust anchor and wave-2 p2p lookup key. A wave-2
        /// source resolves by THIS and ignores `upstream_hint`.
        hash: NarHash,
        /// The EXACT `nar/`-relative token the request came in on, for wave-1
        /// HTTP delivery. Carried explicitly - NOT reconstructed from `hash` -
        /// because NarHash -> token is one-to-MANY: two narinfos with identical
        /// uncompressed NAR content but different compression (xz vs zstd vs
        /// none) share a NarHash yet have different tokens (FileHash-of-compressed
        /// differs). Deriving the token from the hash would serve the wrong
        /// compressed bytes for a request and break S1 byte-identity. Typed as a
        /// transport hint so it can never masquerade as the identity.
        upstream_hint: NarPathToken,
        /// The narinfo TRANSPORT descriptor (`Compression` only; `FileSize` is
        /// deliberately NOT carried - see [`NarinfoTransport`]) the daemon
        /// learned when it served this NAR's narinfo. The HTTP-delivery path uses it
        /// to bound the on-wire body in the RIGHT unit (TASK-25): the AUTHORITATIVE
        /// `Compression` decides raw-vs-compressed, never the URL suffix. The p2p
        /// source serves only a `Raw` transport (it streams the raw NAR and bounds by
        /// the signed NarSize itself) and refuses any other before a lookup, so raw
        /// bytes are never served under a compressed narinfo (TASK-338).
        transport: NarinfoTransport,
    },
    /// Un-correlated cold-start fallback: the raw URL token. HTTP-only.
    UpstreamPath(NarPathToken),
}

/// One upstream response, uniform across narinfo, NAR and passthrough.
///
/// `status` is carried verbatim so the serving layer can honour status fidelity
/// (AC#4): a 404 upstream stays a 404 to the client, a 403 stays a 403. Mapping
/// either to a 5xx would make Nix mark the whole substituter failed instead of
/// "this path is absent here, fall back".
///
/// `source` carries the actual selected serve source when a non-upstream source
/// (such as a LAN/P2P peer) produced the response; `None` means the configured
/// HTTP upstream (`App::upstream_label`).
pub struct UpstreamResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: NarBody,
    pub source: Option<String>,
}

/// Upper bound on a buffered narinfo body, applied at EVERY layer that buffers
/// one (the upstream read, the serving layer, the disk cache) so the memory
/// bound is real - a read that STOPS at this cap, never an 8 MiB pre-buffer with
/// a late guard (codex re-gate). A real narinfo is ~1 KB; 2 MiB is generously
/// safe and past it the response is not a narinfo.
pub const MAX_NARINFO_BYTES: usize = 2 * 1024 * 1024;

/// Trim ASCII whitespace and lower-case ASCII letters of a raw header token,
/// leaving any non-ASCII (obs-text) bytes as-is so a garbage token cannot
/// accidentally collide with a real header name.
pub(crate) fn ascii_lower_trim(bytes: &[u8]) -> Vec<u8> {
    let start = bytes.iter().position(|b| !b.is_ascii_whitespace());
    let end = bytes.iter().rposition(|b| !b.is_ascii_whitespace());
    match (start, end) {
        (Some(s), Some(e)) => bytes[s..=e]
            .iter()
            .map(|b| b.to_ascii_lowercase())
            .collect(),
        _ => Vec::new(),
    }
}

/// True unless the response's `Transfer-Encoding` is ABSENT or EXACTLY a single
/// `chunked`/`identity` token (codex re-gate #2b). hyper strips only ONE final
/// `chunked` framing, so ANY additional coding - a non-chunked token like `gzip`,
/// OR a duplicate `chunked, chunked` - leaves a body hyper did not fully decode.
/// An EMPTY list member (`chunked,`) is equally rejected: it is a malformed list
/// (RFC 7230 §7 #rule: a sender MUST NOT generate an empty element), and trimming
/// the emptiness away would accept a body whose declared coding disagrees with
/// the list actually sent. The daemon fails closed on such a response (never
/// emits a body whose declared coding disagrees with its bytes), and it must
/// NEVER be cached (see `narinfo_cache`). Absent TE, or a lone
/// `chunked`/`identity`, is fine.
pub(crate) fn has_unsupported_transfer_coding(headers: &HeaderMap) -> bool {
    let mut tokens = Vec::new();
    for value in headers.get_all(http::header::TRANSFER_ENCODING) {
        for tok in value.as_bytes().split(|&b| b == b',') {
            let t = ascii_lower_trim(tok);
            if t.is_empty() {
                // An empty member is a malformed coding list, never a lone
                // `chunked` with trailing noise: fail closed on it.
                return true;
            }
            tokens.push(t);
        }
    }
    match tokens.as_slice() {
        [] => false,
        [one] => one.as_slice() != b"chunked" && one.as_slice() != b"identity",
        _ => true, // more than one coding: fail closed (incl. `chunked, chunked`)
    }
}

/// True if the response carries BOTH `Transfer-Encoding` and `Content-Length`
/// (codex re-gate, RFC 7230 §3.3.3). A sender MUST NOT send both; when they
/// conflict a recipient must ignore Content-Length, and the combination is a
/// classic request/response-smuggling framing that hyper does not reliably
/// de-chunk. Rather than forward an ambiguously-framed body (which truncated the
/// client to the bogus `Content-Length`), the daemon FAILS CLOSED (502) - the
/// clean, safe outcome. Also gates cache insertion: never cache such a response.
pub(crate) fn has_ambiguous_framing(headers: &HeaderMap) -> bool {
    headers.contains_key(http::header::TRANSFER_ENCODING)
        && headers.contains_key(http::header::CONTENT_LENGTH)
}

/// True if any `Connection` header value is not a clean comma-separated list of
/// TOKENS (RFC 7230 §6.1): split on commas, each member may carry surrounding
/// whitespace, but a member with INTERNAL whitespace is not one token - it is two
/// tokens fused (an obs-fold hyper already unfolded into a space, or a
/// whitespace-separated smuggle: `X-Hop X-Other` names no field, so a real
/// `X-Hop` would be forwarded instead of stripped). Also true for any byte that
/// is not a token char (obs-text, control, etc.). We cannot know which fields
/// such a value names, so the daemon FAILS CLOSED on it rather than
/// forward-verbatim on a parse anomaly. A well-formed `Connection` (all token
/// chars) is parsed normally and its listed fields stripped.
pub(crate) fn connection_header_is_malformed(headers: &HeaderMap) -> bool {
    for value in headers.get_all(http::header::CONNECTION) {
        for member in value.as_bytes().split(|&b| b == b',') {
            for b in ascii_lower_trim(member) {
                if !is_http_token_char(b) {
                    return true;
                }
            }
        }
    }
    false
}

/// RFC 7230 `tchar`: the characters allowed in an HTTP token (field name).
fn is_http_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// Why an upstream access could not produce a response at all.
///
/// Distinct from a non-200 *response* (which is an `UpstreamResponse` with that
/// status): these are transport failures the serving layer turns into a fast,
/// clean gateway error so Nix falls back quickly (S2 / AC#6 - no hangs on the
/// build path).
#[derive(Debug)]
pub enum SourceError {
    /// Could not reach the upstream (connect refused/timeout, reset before
    /// headers). Mapped to a fast 502.
    Unreachable(String),
    /// The transfer exceeds the signed size bound (PRD risk 6, claim-spam abort).
    /// Produced by a wave-2 p2p `NarSource` transferring the raw NAR against its
    /// signed NarSize (task-25). Wave-1 `UpstreamHttp` does NOT produce it: its
    /// upstream is the trusted CDN (no claim-spam), and it downloads the
    /// compressed file, for which NarSize is the wrong unit.
    TooLarge { limit: u64, declared: u64 },
    /// Any other upstream/protocol error. Mapped to a fast 502.
    Upstream(String),
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SourceError::Unreachable(why) => write!(f, "upstream unreachable: {why}"),
            SourceError::TooLarge { limit, declared } => {
                write!(f, "declared size {declared} exceeds bound {limit}")
            }
            SourceError::Upstream(why) => write!(f, "upstream error: {why}"),
        }
    }
}

impl std::error::Error for SourceError {}

/// Narinfo lookup. Wave-1 impl fetches upstream HTTP; task-8 layers a disk
/// cache in front; v2 adds a p2p relay - all behind this one method.
#[async_trait]
pub trait NarinfoSource: Send + Sync {
    async fn fetch(&self, store_hash: &StoreHash) -> Result<UpstreamResponse, SourceError>;

    /// Budget-aware variant (TASK-33). `budget` is the remaining end-to-end
    /// header-wait time propagated by a DOWNSTREAM chain client (the daemon that
    /// sent us this request), or `None` when we are the chain ENTRY (the client
    /// - e.g. Nix - sent no budget). It exists so a daemon chain shares ONE
    /// honest end-to-end deadline instead of each hop re-granting a fresh, fixed
    /// per-hop `header_timeout`.
    ///
    /// The DEFAULT ignores `budget` and calls [`Self::fetch`]: correct for every
    /// source that does NOT issue a serial HTTP-chain request (the disk-cache HIT
    /// path, p2p sources, test fakes). Only [`crate::upstream::UpstreamHttp`]
    /// overrides it to consume the budget - capping its upstream header-wait to
    /// `min(header_timeout, budget - setup)` and propagating the decremented
    /// remainder on its outbound request - and [`crate::narinfo_cache`] forwards
    /// it through the cache-MISS path so the wrapped upstream still composes.
    async fn fetch_within(
        &self,
        store_hash: &StoreHash,
        budget: Option<Duration>,
    ) -> Result<UpstreamResponse, SourceError> {
        let _ = budget;
        self.fetch(store_hash).await
    }
}

/// NAR resolution by content identity ([`NarKey`]) to a verified byte stream.
///
/// `expected_size` is the signed NarSize bound on the raw NAR (`Some` on a
/// correlated request, `None` on the cold-start fallback). It crosses the seam so
/// a wave-2 raw-NAR source can enforce the risk-6 abort (task-25). Wave-1
/// `UpstreamHttp` deliberately ignores it - see [`crate::upstream`] for why
/// (trusted upstream, and NarSize is the wrong unit for the compressed download).
///
/// "Verified" is contract, not yet cryptographic in wave 1: the wave-1
/// `UpstreamHttp` relays upstream bytes faithfully, and the Nix client remains
/// the ultimate arbiter of NarHash (S1). A wave-2 iroh source verifies BLAKE3
/// incrementally before returning bytes, and it handles
/// [`NarKey::SignedNarHash`] while rejecting [`NarKey::UpstreamPath`] (it has no
/// URL to fetch).
#[async_trait]
pub trait NarSource: Send + Sync {
    async fn resolve(
        &self,
        key: &NarKey,
        expected_size: Option<SignedNarSize>,
    ) -> Result<UpstreamResponse, SourceError>;

    /// Budget-aware variant (TASK-33); see [`NarinfoSource::fetch_within`] for the
    /// end-to-end chain budget semantics. The DEFAULT ignores `budget` and calls
    /// [`Self::resolve`]; [`crate::upstream::UpstreamHttp`] overrides it. A p2p
    /// `NarSource` legitimately ignores it - it resolves over its own transport,
    /// not a serial HTTP hop - so the HTTP-chain budget does not apply.
    async fn resolve_within(
        &self,
        key: &NarKey,
        expected_size: Option<SignedNarSize>,
        budget: Option<Duration>,
    ) -> Result<UpstreamResponse, SourceError> {
        let _ = budget;
        self.resolve(key, expected_size).await
    }
}

/// Wave-1-only transparent passthrough for path kinds that are neither narinfo
/// nor NAR (`log/*`, `*.ls`, `debuginfo/*`). Not a capability seam - see the
/// module docs. Exists so `nix log` and friends never break (AC#4) while
/// keeping every HTTP-client call inside `upstream.rs`.
#[async_trait]
pub trait RawUpstream: Send + Sync {
    async fn get(&self, path: &str) -> Result<UpstreamResponse, SourceError>;

    /// Budget-aware variant (TASK-33); see [`NarinfoSource::fetch_within`]. The
    /// DEFAULT ignores `budget` and calls [`Self::get`];
    /// [`crate::upstream::UpstreamHttp`] overrides it so `log/*`/`*.ls`
    /// passthrough on a daemon chain shares the same end-to-end budget.
    async fn get_within(
        &self,
        path: &str,
        budget: Option<Duration>,
    ) -> Result<UpstreamResponse, SourceError> {
        let _ = budget;
        self.get(path).await
    }
}
