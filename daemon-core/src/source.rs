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
    /// Parse a strict 32-character Nix store-path hash (lowercase Nix base-32 only).
    /// Rejects wrong lengths, path separators, dots, NUL bytes, whitespace, uppercase,
    /// non-ASCII, and omitted Nix base-32 letters (`e`, `o`, `t`, `u`).
    pub fn parse(raw: &str) -> Option<Self> {
        crate::nixbase32::is_valid_store_hash_bytes(raw.as_bytes())
            .then(|| StoreHash(raw.to_string()))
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
pub struct NarPathToken {
    value: String,
    // Pin policy to the request across peer awaits and catalog eviction.
    lan_only: bool,
}

impl NarPathToken {
    pub fn new(value: impl Into<String>) -> Self {
        NarPathToken {
            value: value.into(),
            lan_only: false,
        }
    }
    pub(crate) fn restrict_to_lan(mut self, lan_only: bool) -> Self {
        self.lan_only |= lan_only;
        self
    }
    pub fn as_str(&self) -> &str {
        &self.value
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

impl NarKey {
    pub(crate) fn lan_only(&self) -> bool {
        match self {
            Self::SignedNarHash { upstream_hint, .. } => upstream_hint.lan_only,
            Self::UpstreamPath(token) => token.lan_only,
        }
    }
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

/// Parse a strict RFC 7230 `Content-Length` value (`1*DIGIT`, ASCII digits only).
/// Rejects empty values, signs (`+`/`-`), whitespace, commas, control characters,
/// non-ASCII bytes, and `u64` overflow.
pub(crate) fn parse_content_length(raw: &[u8]) -> Option<u64> {
    if raw.is_empty() {
        return None;
    }
    let mut acc: u64 = 0;
    for &b in raw {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
    }
    Some(acc)
}

/// Parse and validate every `Content-Length` header per RFC 7230 §3.3.2-§3.3.3.
/// Returns `Ok(None)` when absent, `Ok(Some(len))` when every present value is a valid
/// strict `1*DIGIT` `u64` agreeing on `len`, and `Err(())` when any value is malformed
/// or two values disagree.
pub(crate) fn strict_content_length(headers: &HeaderMap) -> Result<Option<u64>, ()> {
    let mut seen: Option<u64> = None;
    for value in headers.get_all(http::header::CONTENT_LENGTH) {
        let parsed = parse_content_length(value.as_bytes()).ok_or(())?;
        if let Some(prev) = seen
            && prev != parsed
        {
            return Err(());
        }
        seen = Some(parsed);
    }
    Ok(seen)
}

/// True if any `Content-Length` header is malformed or multiple `Content-Length`
/// headers carry conflicting values (fail closed against response-smuggling desync).
pub(crate) fn has_invalid_content_length(headers: &HeaderMap) -> bool {
    strict_content_length(headers).is_err()
}

/// Validate one raw `Transfer-Encoding` header value slice in a single allocation-free
/// O(n) pass. Returns `Some(count)` with the number of supported (`chunked`/`identity`)
/// tokens if every comma-separated member is non-empty and matches `chunked` or
/// `identity` (ASCII case-insensitive after trimming outer ASCII whitespace); returns
/// `None` on any empty member (such as `chunked,`), unsupported coding, or internal
/// whitespace smuggling.
pub(crate) fn count_supported_transfer_codings(value: &[u8]) -> Option<usize> {
    #[derive(Clone, Copy)]
    enum State {
        Before,
        Inside {
            len: usize,
            maybe_chunked: bool,
            maybe_identity: bool,
        },
        After,
    }

    const CHUNKED: &[u8; 7] = b"chunked";
    const IDENTITY: &[u8; 8] = b"identity";

    let mut state = State::Before;
    let mut count = 0usize;

    for &b in value {
        match state {
            State::Before => {
                if b.is_ascii_whitespace() {
                    // Skip leading ASCII whitespace before a member token.
                } else if b == b',' {
                    return None;
                } else {
                    let lo = b.to_ascii_lowercase();
                    let maybe_chunked = lo == CHUNKED[0];
                    let maybe_identity = lo == IDENTITY[0];
                    if !maybe_chunked && !maybe_identity {
                        return None;
                    }
                    state = State::Inside {
                        len: 1,
                        maybe_chunked,
                        maybe_identity,
                    };
                }
            }
            State::Inside {
                len,
                maybe_chunked,
                maybe_identity,
            } => {
                if b == b',' {
                    if !((maybe_chunked && len == CHUNKED.len())
                        || (maybe_identity && len == IDENTITY.len()))
                    {
                        return None;
                    }
                    count += 1;
                    state = State::Before;
                } else if b.is_ascii_whitespace() {
                    if !((maybe_chunked && len == CHUNKED.len())
                        || (maybe_identity && len == IDENTITY.len()))
                    {
                        return None;
                    }
                    count += 1;
                    state = State::After;
                } else {
                    let lo = b.to_ascii_lowercase();
                    let mc = maybe_chunked && len < CHUNKED.len() && CHUNKED[len] == lo;
                    let mi = maybe_identity && len < IDENTITY.len() && IDENTITY[len] == lo;
                    if !mc && !mi {
                        return None;
                    }
                    state = State::Inside {
                        len: len + 1,
                        maybe_chunked: mc,
                        maybe_identity: mi,
                    };
                }
            }
            State::After => {
                if b.is_ascii_whitespace() {
                    // Skip trailing ASCII whitespace before `,` or end.
                } else if b == b',' {
                    state = State::Before;
                } else {
                    return None;
                }
            }
        }
    }

    match state {
        State::Before => None,
        State::Inside {
            len,
            maybe_chunked,
            maybe_identity,
        } => {
            if (maybe_chunked && len == CHUNKED.len()) || (maybe_identity && len == IDENTITY.len())
            {
                Some(count + 1)
            } else {
                None
            }
        }
        State::After => Some(count),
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
    let mut total = 0usize;
    for value in headers.get_all(http::header::TRANSFER_ENCODING) {
        let Some(n) = count_supported_transfer_codings(value.as_bytes()) else {
            return true;
        };
        total = total.saturating_add(n);
        if total > 1 {
            return true;
        }
    }
    false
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

/// True if one raw `Connection` header value slice contains any comma-separated member
/// that, after outer ASCII whitespace trimming, includes a non-`tchar` byte (internal
/// whitespace smuggling, control bytes, or obs-text). Single-pass O(n) state machine.
pub(crate) fn connection_value_is_malformed(value: &[u8]) -> bool {
    #[derive(Clone, Copy)]
    enum State {
        Before,
        Inside,
        After,
    }
    let mut state = State::Before;
    for &b in value {
        match state {
            State::Before => {
                if b == b',' || b.is_ascii_whitespace() {
                    // Empty comma member or leading whitespace before a token.
                } else if is_http_token_char(b) {
                    state = State::Inside;
                } else {
                    return true;
                }
            }
            State::Inside => {
                if b == b',' {
                    state = State::Before;
                } else if b.is_ascii_whitespace() {
                    state = State::After;
                } else if is_http_token_char(b) {
                    // Continue current token.
                } else {
                    return true;
                }
            }
            State::After => {
                if b == b',' {
                    state = State::Before;
                } else if b.is_ascii_whitespace() {
                    // Trailing whitespace after token before comma or end.
                } else {
                    // Non-whitespace after whitespace inside one comma member: internal
                    // whitespace smuggling (e.g. `X-Hop X-Other`) or invalid byte.
                    return true;
                }
            }
        }
    }
    false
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
    headers
        .get_all(http::header::CONNECTION)
        .iter()
        .any(|value| connection_value_is_malformed(value.as_bytes()))
}

/// Single fail-closed response-header gate shared by the serving layer and the
/// narinfo disk cache: reject unsupported transfer codings, malformed `Connection`
/// tokens, dual `Transfer-Encoding` + `Content-Length` framing, and malformed or
/// conflicting `Content-Length` headers.
pub fn headers_must_fail_closed(headers: &HeaderMap) -> bool {
    has_unsupported_transfer_coding(headers)
        || connection_header_is_malformed(headers)
        || has_ambiguous_framing(headers)
        || has_invalid_content_length(headers)
}

/// RFC 7230 `tchar`: the characters allowed in an HTTP token (field name).
fn is_http_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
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

/// Classify signed metadata on the bounded blocking pool alongside allowlist verification.
pub type LanClassifier = std::sync::Arc<dyn Fn(&[u8]) -> bool + Send + Sync>;

/// Narinfo lookup. Wave-1 impl fetches upstream HTTP; task-8 layers a disk
/// cache in front; v2 adds a p2p relay - all behind this one method.
#[async_trait]
pub trait NarinfoSource: Send + Sync {
    /// A previous upstream miss must never authorize a custom answer on a
    /// subsequent request. Disk correlation for NAR URLs remains available.
    fn requires_fresh_authority(&self) -> bool {
        false
    }

    /// Whether a raw fallback would reveal a pool-only store path. Classify
    /// signed bytes, including cache hits, independently of live peers.
    fn lan_classifier(self: std::sync::Arc<Self>) -> Option<LanClassifier> {
        None
    }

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

/// Outcome of an attempt in the primary slot of a fallback chain.
/// An upstream hedge is already the secondary attempt, even if it failed.
pub enum PrimaryOutcome {
    Primary(Result<UpstreamResponse, SourceError>),
    HedgedUpstream(Result<UpstreamResponse, SourceError>),
}

impl PrimaryOutcome {
    pub(crate) fn into_result(self) -> Result<UpstreamResponse, SourceError> {
        match self {
            Self::Primary(result) | Self::HedgedUpstream(result) => result,
        }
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

    /// Primary sources which can race their own upstream must identify its
    /// answer so the outer fallback does not repeat the same HTTP request.
    async fn resolve_primary(
        &self,
        key: &NarKey,
        expected_size: Option<SignedNarSize>,
        budget: Option<Duration>,
    ) -> PrimaryOutcome {
        PrimaryOutcome::Primary(self.resolve_within(key, expected_size, budget).await)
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

#[cfg(test)]
mod tests {
    use super::*;
    use http::header::{CONNECTION, CONTENT_LENGTH, HeaderName, HeaderValue, TRANSFER_ENCODING};
    use proptest::prelude::*;

    #[test]
    fn store_hash_parse_enforces_strict_nixbase32_and_rejects_traversal() {
        let valid = "0123456789abcdfghijklmnpqrsvwxyz";
        assert_eq!(StoreHash::parse(valid).unwrap().as_str(), valid);
        for bad in [
            "",
            "0123456789abcdfghijklmnpqrsvwxy",
            "0123456789abcdfghijklmnpqrsvwxyz0",
            "../0123456789abcdfghijklmnpqrsvw",
            "0123456789abcdf/hijklmnpqrsvwxyz",
            "0123456789abcdf\0hijklmnpqrsvwxyz",
            "0123456789abcdf hijklmnpqrsvwxyz",
            "0123456789ABCDFghijklmnpqrsvwxyz",
            "0123456789abcdeghijklmnpqrsvwxyz",
            "0123456789abcdoghijklmnpqrsvwxyz",
            "0123456789abcdtghijklmnpqrsvwxyz",
            "0123456789abcdughijklmnpqrsvwxyz",
        ] {
            assert!(StoreHash::parse(bad).is_none(), "must reject {bad:?}");
        }
    }

    fn token_strategy() -> impl Strategy<Value = String> {
        prop::collection::vec(
            prop::sample::select(vec![
                'a', 'b', 'x', 'z', '0', '9', '-', '_', 'X', 'H', 'o', 'p',
            ]),
            1..=10,
        )
        .prop_map(|chars| chars.into_iter().collect())
    }

    #[derive(Debug, Clone)]
    enum HostileFramingCase {
        DualTeAndCl {
            te: String,
            cl: u64,
        },
        ConflictingDuplicateCl {
            first: u64,
            second: u64,
        },
        MalformedCl {
            raw: Vec<u8>,
        },
        HostileTe {
            raw: Vec<u8>,
        },
        ConnectionInternalWhitespace {
            left: String,
            ws: u8,
            right: String,
        },
        ConnectionControlOrObsText {
            prefix: String,
            bad_byte: u8,
            suffix: String,
        },
    }

    fn hostile_framing_strategy() -> impl Strategy<Value = HostileFramingCase> {
        let dual = (
            prop::sample::select(vec![
                "chunked".to_string(),
                "identity".to_string(),
                "CHUNKED".to_string(),
                "gzip, chunked".to_string(),
            ]),
            any::<u64>(),
        )
            .prop_map(|(te, cl)| HostileFramingCase::DualTeAndCl { te, cl });

        let conflicting_cl = (any::<u64>(), 1u64..=1_000_000).prop_map(|(a, delta)| {
            let b = a.wrapping_add(delta);
            HostileFramingCase::ConflictingDuplicateCl {
                first: a,
                second: if b == a { a.wrapping_add(1) } else { b },
            }
        });

        let malformed_cl = prop_oneof![
            Just(b"".to_vec()),
            (0u64..100_000).prop_map(|n| format!("+{n}").into_bytes()),
            (1u64..100_000).prop_map(|n| format!("-{n}").into_bytes()),
            (0u64..100_000).prop_map(|n| format!(" {n}").into_bytes()),
            (0u64..100_000).prop_map(|n| format!("{n} ").into_bytes()),
            (0u64..1000, 0u64..1000).prop_map(|(a, b)| format!("{a} {b}").into_bytes()),
            (0u64..1000, 0u64..1000).prop_map(|(a, b)| format!("{a}, {b}").into_bytes()),
            (1616u64..=9999).prop_map(|tail| format!("1844674407370955{tail:04}").into_bytes()),
            (0u8..=9).prop_map(|d| format!("18446744073709551615{d}").into_bytes()),
            token_strategy().prop_map(|t| format!("x{t}").into_bytes()),
        ]
        .prop_map(|raw| HostileFramingCase::MalformedCl { raw });

        let hostile_te = prop_oneof![
            Just(b"".to_vec()),
            Just(b"   ".to_vec()),
            Just(b",".to_vec()),
            Just(b"chunked,".to_vec()),
            Just(b",chunked".to_vec()),
            Just(b"chunked, ".to_vec()),
            Just(b"identity,".to_vec()),
            Just(b"chunked, chunked".to_vec()),
            Just(b"chunked, identity".to_vec()),
            Just(b"gzip, chunked".to_vec()),
            Just(b"chu nked".to_vec()),
            Just(b"chunked\tclose".to_vec()),
            Just(b"deflate".to_vec()),
        ]
        .prop_map(|raw| HostileFramingCase::HostileTe { raw });

        let conn_ws = (
            token_strategy(),
            prop::sample::select(vec![b' ', b'\t']),
            token_strategy(),
        )
            .prop_map(|(left, ws, right)| {
                HostileFramingCase::ConnectionInternalWhitespace { left, ws, right }
            });

        let conn_ctrl = (
            token_strategy(),
            prop_oneof![0x00u8..=0x08, 0x0au8..=0x1f, Just(0x7fu8), 0x80u8..=0xff],
            token_strategy(),
        )
            .prop_map(|(prefix, bad_byte, suffix)| {
                HostileFramingCase::ConnectionControlOrObsText {
                    prefix,
                    bad_byte,
                    suffix,
                }
            });

        prop_oneof![
            2 => dual,
            2 => conflicting_cl,
            2 => malformed_cl,
            2 => hostile_te,
            2 => conn_ws,
            2 => conn_ctrl,
        ]
    }

    #[test]
    fn prop_hostile_http_framing_headers_always_fail_closed() {
        let benign = prop::collection::vec((token_strategy(), token_strategy()), 0..=4);
        crate::prop_support::runner()
            .run(&(hostile_framing_strategy(), benign), |(case, extras)| {
                let mut headers = HeaderMap::new();
                for (k, v) in &extras {
                    if let (Ok(name), Ok(val)) = (
                        HeaderName::from_bytes(format!("x-benign-{k}").as_bytes()),
                        HeaderValue::from_str(v),
                    ) {
                        headers.append(name, val);
                    }
                }

                match case {
                    HostileFramingCase::DualTeAndCl { te, cl } => {
                        headers.append(TRANSFER_ENCODING, HeaderValue::from_str(&te).unwrap());
                        headers.append(CONTENT_LENGTH, HeaderValue::from(cl));
                        prop_assert!(has_ambiguous_framing(&headers));
                        prop_assert!(headers_must_fail_closed(&headers));
                    }
                    HostileFramingCase::ConflictingDuplicateCl { first, second } => {
                        headers.append(CONTENT_LENGTH, HeaderValue::from(first));
                        headers.append(CONTENT_LENGTH, HeaderValue::from(second));
                        prop_assert!(strict_content_length(&headers).is_err());
                        prop_assert!(has_invalid_content_length(&headers));
                        prop_assert!(headers_must_fail_closed(&headers));
                    }
                    HostileFramingCase::MalformedCl { raw } => {
                        prop_assert_eq!(parse_content_length(&raw), None);
                        if let Ok(val) = HeaderValue::from_bytes(&raw) {
                            headers.append(CONTENT_LENGTH, val);
                            prop_assert!(strict_content_length(&headers).is_err());
                            prop_assert!(headers_must_fail_closed(&headers));
                        }
                    }
                    HostileFramingCase::HostileTe { raw } => {
                        if let Ok(val) = HeaderValue::from_bytes(&raw) {
                            headers.append(TRANSFER_ENCODING, val);
                            prop_assert!(has_unsupported_transfer_coding(&headers));
                            prop_assert!(headers_must_fail_closed(&headers));
                        }
                    }
                    HostileFramingCase::ConnectionInternalWhitespace { left, ws, right } => {
                        let mut raw = left.into_bytes();
                        raw.push(ws);
                        raw.extend_from_slice(right.as_bytes());
                        prop_assert!(connection_value_is_malformed(&raw));
                        let val = HeaderValue::from_bytes(&raw).unwrap();
                        headers.append(CONNECTION, val);
                        prop_assert!(connection_header_is_malformed(&headers));
                        prop_assert!(headers_must_fail_closed(&headers));
                    }
                    HostileFramingCase::ConnectionControlOrObsText {
                        prefix,
                        bad_byte,
                        suffix,
                    } => {
                        let mut raw = prefix.into_bytes();
                        raw.push(bad_byte);
                        raw.extend_from_slice(suffix.as_bytes());
                        prop_assert!(connection_value_is_malformed(&raw));
                        if let Ok(val) = HeaderValue::from_bytes(&raw) {
                            headers.append(CONNECTION, val);
                            prop_assert!(connection_header_is_malformed(&headers));
                            prop_assert!(headers_must_fail_closed(&headers));
                        }
                    }
                }
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn prop_well_formed_http_framing_is_accepted_and_strictly_parsed() {
        let strategy = (
            any::<bool>(),
            any::<u64>(),
            prop::collection::vec(token_strategy(), 0..=4),
        );
        crate::prop_support::runner()
            .run(&strategy, |(use_te, cl, conn_tokens)| {
                let mut headers = HeaderMap::new();
                if use_te {
                    let te = if cl % 2 == 0 { "chunked" } else { "identity" };
                    headers.insert(TRANSFER_ENCODING, HeaderValue::from_static(te));
                } else {
                    headers.insert(CONTENT_LENGTH, HeaderValue::from(cl));
                }
                if !conn_tokens.is_empty() {
                    let joined = conn_tokens.join(", ");
                    headers.insert(CONNECTION, HeaderValue::from_str(&joined).unwrap());
                }
                prop_assert!(!headers_must_fail_closed(&headers));
                if use_te {
                    prop_assert_eq!(strict_content_length(&headers), Ok(None));
                } else {
                    prop_assert_eq!(strict_content_length(&headers), Ok(Some(cl)));
                }
                Ok(())
            })
            .unwrap();
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(10)]
    fn proof_parse_content_length_rejects_non_digits() {
        let buf: [u8; 8] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= buf.len());
        let slice = &buf[..len];

        let mut all_digits = len > 0;
        let mut expected: u64 = 0;
        for &b in slice {
            if !b.is_ascii_digit() {
                all_digits = false;
            } else {
                expected = expected * 10 + u64::from(b - b'0');
            }
        }

        let got = parse_content_length(slice);
        if all_digits {
            assert_eq!(got, Some(expected));
        } else {
            assert_eq!(got, None);
        }
    }

    #[kani::proof]
    #[kani::unwind(23)]
    fn proof_parse_content_length_rejects_u64_overflow() {
        // Focus on the exact u64::MAX (18446744073709551615) 20-digit boundary:
        // prefix "1844674407370955" (16 digits) + 4 arbitrary ASCII digits, plus an
        // optional 21st arbitrary ASCII digit to prove both 20-digit boundary overflow
        // and 21-digit overflow fail closed.
        let mut buf = [0u8; 21];
        buf[..16].copy_from_slice(b"1844674407370955");
        let tail: [u8; 5] = kani::any();
        for i in 0..5 {
            kani::assume(tail[i].is_ascii_digit());
            buf[16 + i] = tail[i];
        }
        let len: usize = kani::any();
        kani::assume(len == 20 || len == 21);
        let slice = &buf[..len];

        let tail4 = u64::from(tail[0] - b'0') * 1000
            + u64::from(tail[1] - b'0') * 100
            + u64::from(tail[2] - b'0') * 10
            + u64::from(tail[3] - b'0');
        let got = parse_content_length(slice);
        if len == 20 && tail4 <= 1615 {
            assert_eq!(got, Some(18_446_744_073_709_550_000 + tail4));
        } else {
            assert_eq!(got, None);
        }
    }

    #[kani::proof]
    #[kani::unwind(11)]
    fn proof_transfer_encoding_rejects_empty_members_and_smuggling() {
        let buf: [u8; 9] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= buf.len());
        let slice = &buf[..len];

        let got = count_supported_transfer_codings(slice);

        // Empty slice, leading comma, trailing comma (e.g. `chunked,`), or consecutive
        // commas (`,,`) must always be rejected.
        if len == 0 || slice[0] == b',' || slice[len - 1] == b',' {
            assert_eq!(got, None);
        }
        if len >= 2 {
            let idx: usize = kani::any();
            kani::assume(idx < len - 1);
            if slice[idx] == b',' && slice[idx + 1] == b',' {
                assert_eq!(got, None);
            }
        }

        // For len <= 9, at most one `chunked` (7B) or `identity` (8B) token can fit;
        // any accepted slice must have count == 1 and contain no comma or internal
        // whitespace between non-whitespace bytes.
        if let Some(count) = got {
            assert_eq!(count, 1);
            for &b in slice {
                assert_ne!(b, b',');
            }
            if len >= 3 {
                let i: usize = kani::any();
                let j: usize = kani::any();
                let k: usize = kani::any();
                kani::assume(i < j && j < k && k < len);
                assert!(
                    !(slice[i].is_ascii_alphabetic()
                        && slice[j].is_ascii_whitespace()
                        && slice[k].is_ascii_alphabetic())
                );
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(10)]
    fn proof_connection_validator_rejects_internal_whitespace_and_non_tchar() {
        let buf: [u8; 8] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= buf.len());
        let slice = &buf[..len];

        let malformed = connection_value_is_malformed(slice);

        // Any byte that is neither a comma, ASCII whitespace, nor an RFC 7230 tchar
        // (including control bytes and obs-text) must be rejected.
        if len > 0 {
            let i: usize = kani::any();
            kani::assume(i < len);
            let b = slice[i];
            if b != b',' && !b.is_ascii_whitespace() && !is_http_token_char(b) {
                assert!(malformed);
            }
        }

        // Internal whitespace smuggling: two token chars separated by whitespace with
        // no intervening comma inside one member must always be rejected.
        if len >= 3 {
            let i: usize = kani::any();
            let j: usize = kani::any();
            let k: usize = kani::any();
            kani::assume(i < j && j < k && k < len);
            let mut has_comma_between = false;
            for &b in &slice[i..=k] {
                if b == b',' {
                    has_comma_between = true;
                }
            }
            if is_http_token_char(slice[i])
                && slice[j].is_ascii_whitespace()
                && is_http_token_char(slice[k])
                && !has_comma_between
            {
                assert!(malformed);
            }
        }
    }
}
