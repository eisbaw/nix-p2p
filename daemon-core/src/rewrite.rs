//! Narinfo transport-field rewrite (task-49: populate the wave-1 empty allowlist).
//!
//! ## Why this module exists
//!
//! A Nix client handed a narinfo follows its `URL`, `Compression`, `FileHash`
//! and `FileSize` to download a file, then verifies:
//!   1. `sha256(downloaded bytes) == FileHash` and `len == FileSize` (transport);
//!   2. after decompressing per `Compression`, `sha256(nar) == NarHash` and
//!      `len == NarSize`, and `Sig` verifies over the fingerprint
//!      `1;StorePath;NarHash;NarSize;References` (the TRUST anchor).
//!
//! cache.nixos.org narinfos describe a COMPRESSED file (`Compression: xz`,
//! `URL: nar/<h>.nar.xz`, `FileHash`/`FileSize` = the compressed transfer). But a
//! peer serves the RAW (uncompressed) NAR - the addressed unit
//! `BLAKE3(RawNarV1)` (see [`crate::content_id`]). If the daemon hands the client
//! the upstream narinfo but serves raw bytes, gate 1 fails before gate 2 is even
//! reached: `sha256(raw) != FileHash(compressed)`. So for a peer-served path the
//! daemon MUST rewrite the narinfo's UNSIGNED transport fields to describe the RAW
//! nar it will actually serve, while leaving the SIGNED fields byte-identical.
//!
//! ## Signed vs unsigned (the trust invariant)
//!
//! The ed25519 `Sig` covers ONLY `1;StorePath;NarHash;NarSize;References`. Those,
//! plus `Sig`/`Deriver`/`CA`, are [`SIGNED_FIELDS`] and MUST pass through
//! byte-identical or the client rejects the path. `Compression`, `URL`,
//! `FileHash` and `FileSize` are UNSIGNED - they describe the transport, not the
//! content - and are the [`REWRITE_ALLOWLIST`]: the only fields [`to_raw`] may
//! change. Rewriting anything outside this allowlist is a security event (PRD
//! "Trust invariant"), which is why the allowlist and the signed-field set are
//! separate named constants, cross-checked by a test.
//!
//! ## The rewrite (and why it needs no sha256)
//!
//! For a raw nar served with `Compression: none`, the downloaded file IS the raw
//! nar, so gate-1's `FileHash = sha256(file) = sha256(raw nar) = NarHash` - the
//! SIGNED value already in the narinfo. Likewise `FileSize = NarSize`. So the
//! rewrite is a pure copy, no hashing:
//!   * `Compression: none`
//!   * `URL: nar/<narhash-digest>.nar` - a raw endpoint whose token is derived
//!     from the SIGNED NarHash, so the follow-up `GET /nar/<token>` correlates
//!     back to the NarHash and dispatches by it (see [`RawRewrite::url_token`]).
//!   * `FileHash: <NarHash value>`   (byte-equal to the signed NarHash)
//!   * `FileSize: <NarSize value>`   (the signed raw size)
//!
//! CARRIED LESSON (the NarSize-vs-FileSize unit trap, recurred 3x): the rewritten
//! `FileSize` is `NarSize` (the RAW size), NOT the upstream `FileSize` (the
//! COMPRESSED transfer). For `Compression: none` they coincide; for xz/zstd the
//! upstream `FileSize` is the compressed size and using it here would make the
//! client's gate-1 length check fail against the raw bytes we serve.
//!
//! ## The `none` fixture is already the canonical raw form
//!
//! An upstream narinfo that is already `Compression: none` has
//! `URL: nar/<narhash>.nar`, `FileHash == NarHash`, `FileSize == NarSize`. Running
//! [`to_raw`] on it therefore reproduces it BYTE-FOR-BYTE (a test pins this): the
//! rewrite converges xz/zstd narinfos onto exactly the representation Nix already
//! accepts for an uncompressed path.
//!
//! ## Fail-fast, never half-rewritten
//!
//! [`to_raw`] rewrites only a WELL-FORMED cache narinfo: it requires `NarHash`,
//! `NarSize`, `URL` and `Compression` present with a parseable `NarSize`/`NarHash`.
//! `FileHash`/`FileSize` are required for a COMPRESSED narinfo (there they are the
//! compressed-transport units, distinct from the signed nar units) but are OPTIONAL
//! for `Compression: none` - an uncompressed narinfo may omit them and Nix defaults
//! each to its nar counterpart, which is exactly the raw bytes the daemon serves, so
//! rejecting that class here would silently disable the p2p path (TASK-220). On any
//! genuine error the caller serves the upstream narinfo VERBATIM (via [`apply`]) -
//! the safe wave-1 path - rather than emit an inconsistent narinfo. It never
//! fabricates a signature-valid narinfo from a malformed one.
//!
//! ## Where the rewrite is triggered (and the peer-miss fallback)
//!
//! [`to_raw`] is a pure function; the SERVING layer decides WHEN to apply it via
//! [`RawServeDecision`]. The rule is: rewrite to raw IFF the daemon will actually
//! serve this NarHash's raw nar (a raw-capable [`crate::source::NarSource`] backs
//! it). Coupling the two is load-bearing - rewriting the URL to a raw endpoint
//! while the NAR path can only fetch the COMPRESSED upstream would hand the client
//! a narinfo the daemon cannot back. So:
//!   * decision = NO (the wave-1 default [`NoRawServe`], and whenever local/p2p
//!     availability is unknown): serve the upstream narinfo verbatim + the
//!     compressed nar from upstream. Pure S2 path, no regression.
//!   * decision = YES: rewrite to raw + serve the raw nar. If the raw source then
//!     FAILS MID-TRANSFER, the [`crate::source::NarSource`] returns a `SourceError`
//!     which the serving layer turns into a fast clean 502, so Nix marks this
//!     substituter's download failed and falls back to the next substituter /
//!     upstream (S2) - the daemon never masks a short or corrupt transfer.
//!
//! The wave-1 daemon binary wires [`NoRawServe`]; task-41 wires the
//! availability-backed decision + the raw NAR source that makes a running node
//! serve node B's raw nar to node A's real nix.

use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;

/// The UNSIGNED transport fields [`to_raw`] may rewrite. This is the single
/// source of truth for "what may change"; everything else is byte-verbatim.
///
/// Populating this (task-49) is the reviewable diff that flips wave-1's
/// byte-verbatim passthrough into transport rewriting for the peer-served path.
pub const REWRITE_ALLOWLIST: &[&str] = &["Compression", "URL", "FileHash", "FileSize"];

/// Fields that must NEVER be rewritten because they are covered by `Sig` (or are
/// themselves the signature / content-address). [`to_raw`] GATES its pass-2
/// rewrite on [`REWRITE_ALLOWLIST`], and `allowlist_never_touches_signed_fields`
/// proves the two sets are disjoint - so a signed field cannot be rewritten
/// structurally, not merely by test convention. Adding any of these to the
/// allowlist would fail that test before it could ever run against a client.
pub const SIGNED_FIELDS: &[&str] = &[
    "StorePath",
    "NarHash",
    "NarSize",
    "References",
    "Deriver",
    "CA",
    "Sig",
];

/// Serve the narinfo on the NORMAL (non-peer) path: byte-verbatim. Nothing is
/// parsed, so unknown fields, odd ordering and multiple `Sig:` lines survive
/// untouched. Returns `Cow::Borrowed` (the original bytes, unchanged).
///
/// This is the transport-field allowlist applied as the empty set: on the normal
/// path the daemon relays the upstream narinfo exactly, and the client fetches the
/// COMPRESSED nar. The peer-served rewrite is [`to_raw`], gated by
/// [`RawServeDecision`].
///
/// `apply` itself borrows and does not copy; the serving layer currently
/// `.into_owned()`s the result to build the response body, so the passthrough does
/// allocate once at that call site (not here). The `Cow` return keeps the door
/// open for a future zero-copy body path.
pub fn apply(body: &[u8]) -> Cow<'_, [u8]> {
    Cow::Borrowed(body)
}

/// Rewrite a narinfo's `URL:` to an ABSOLUTE upstream URL (`base` has no trailing
/// slash), so the client fetches the file from the upstream itself and the daemon is out
/// of that NAR's path. Only the unsigned URL line changes; a URL that is already absolute,
/// a body with no URL, and every other byte stay untouched (a raw/peer narinfo must keep its
/// relative URL, so the CALLER decides when this is allowed). `Cow::Borrowed` when nothing
/// changed.
pub fn absolute_url<'a>(body: &'a [u8], base: &str) -> Cow<'a, [u8]> {
    let starts_at = |i: usize| body.len() >= i + 4 && &body[i..i + 4] == b"URL:";
    // Every URL line's start offset (a line start: 0, or just past a newline).
    let starts: Vec<usize> = std::iter::once(0usize)
        .chain(
            body.iter()
                .enumerate()
                .filter_map(|(i, b)| (b == &b'\n' && i < body.len()).then_some(i + 1)),
        )
        .filter(|&i| starts_at(i))
        .collect();
    if starts.len() != 1 {
        // No URL, or a duplicated one (ambiguous): leave the body untouched.
        return Cow::Borrowed(body);
    }
    let start = starts[0];
    let line_end = body[start..]
        .iter()
        .position(|b| *b == b'\n')
        .map(|n| start + n)
        .unwrap_or(body.len());
    let value = &body[start + 4..line_end];
    let trimmed = value.trim_ascii_start();
    if trimmed.windows(3).any(|w| w == b"://") {
        return Cow::Borrowed(body);
    }
    let mut out = Vec::with_capacity(body.len() + base.len() + 2);
    out.extend_from_slice(&body[..start]);
    out.extend_from_slice(b"URL: ");
    out.extend_from_slice(base.as_bytes());
    out.push(b'/');
    out.extend_from_slice(trimmed);
    out.extend_from_slice(&body[line_end..]);
    Cow::Owned(out)
}

/// The result of rewriting a narinfo to describe the RAW nar the daemon will
/// serve. Carries both the new bytes and the correlation the serving layer must
/// record so the follow-up `GET /nar/<url_token>` dispatches by the SIGNED
/// NarHash (a [`crate::source::NarKey::SignedNarHash`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRewrite {
    /// The rewritten narinfo body. Every SIGNED line is byte-identical to the
    /// input; only the four transport lines differ.
    pub body: Vec<u8>,
    /// The `nar/`-relative URL token the rewritten narinfo now points at, i.e.
    /// what the client requests next: `<narhash-digest>.nar`. Derived from the
    /// signed NarHash so it correlates straight back to it.
    pub url_token: String,
    /// The signed NarHash value (verbatim, e.g. `sha256:0pgsb...`) - the raw
    /// nar's trust-anchored identity and the wave-2 lookup key.
    pub nar_hash: String,
    /// The signed NarSize (uncompressed raw-nar bytes) - the correlation's abort
    /// bound and the rewritten `FileSize`.
    pub nar_size: u64,
}

/// Why a narinfo could not be rewritten to raw form. On any of these the caller
/// serves the upstream narinfo VERBATIM rather than emit an inconsistent one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RewriteError {
    /// Only one value can define each transport or NAR identity field.
    DuplicateField(&'static str),
    /// The input or its rewritten form exceeds the narinfo byte limit.
    TooLarge,
    /// A field required to build a consistent raw narinfo was absent.
    MissingField(&'static str),
    /// `NarSize` was present but not a base-10 `u64`.
    MalformedNarSize(String),
    /// `NarHash` was present but empty / had no usable digest for the URL token.
    MalformedNarHash(String),
}

impl fmt::Display for RewriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RewriteError::DuplicateField(name) => write!(f, "duplicate narinfo field {name}"),
            RewriteError::TooLarge => f.write_str("narinfo exceeds the rewrite byte limit"),
            RewriteError::MissingField(name) => {
                write!(
                    f,
                    "narinfo lacks required field {name:?}; not rewritable to raw"
                )
            }
            RewriteError::MalformedNarSize(_) => f.write_str("malformed NarSize"),
            RewriteError::MalformedNarHash(_) => f.write_str("malformed NarHash"),
        }
    }
}

impl std::error::Error for RewriteError {}

/// The `nar/`-relative URL token [`to_raw`] emits for a signed `NarHash` value:
/// strip any leading `<algo>:` prefix (`sha256:<base32>` -> `<base32>`) and append
/// `.nar`. Returns `None` when the digest part is empty.
pub fn raw_url_token(nar_hash: &str) -> Option<String> {
    let digest = nar_hash.split_once(':').map_or(nar_hash, |(_, d)| d);
    (!digest.is_empty()).then(|| format!("{digest}.nar"))
}

/// Rewrite a narinfo's UNSIGNED transport fields to describe the RAW nar, leaving
/// every SIGNED field byte-identical. See the module docs for the full rationale.
///
/// Two passes are required because a narinfo's field ordering is not fixed
/// (cache.nixos.org emits `URL`/`FileHash`/`FileSize` BEFORE `NarHash`), so the
/// signed values that seed the rewrite must be read before any line is emitted.
pub fn to_raw(body: &[u8]) -> Result<RawRewrite, RewriteError> {
    to_raw_scoped(body, false)
}

/// Nix can retain the URL after the daemon has evicted every correlation.
/// Reserve this namespace so a cache miss can never turn into public traffic.
pub(crate) const LAN_RAW_PREFIX: &str = "nix-p2p-lan-";

/// The returned catalog key remains the canonical raw token, shared with
/// persisted correlation. Only the URL sent to the client carries the scope.
pub(crate) fn to_raw_scoped(body: &[u8], lan_only: bool) -> Result<RawRewrite, RewriteError> {
    if body.len() > crate::source::MAX_NARINFO_BYTES {
        return Err(RewriteError::TooLarge);
    }
    let prefix = if lan_only { LAN_RAW_PREFIX } else { "" };
    // Pass 1: read the signed values we copy, and confirm every transport field
    // we intend to rewrite is actually present (so the output is well-formed).
    let mut nar_hash: Option<&[u8]> = None;
    let mut nar_size_raw: Option<&[u8]> = None;
    let mut compression: Option<&[u8]> = None;
    let (mut url, mut filehash, mut filesize) = (None, None, None);
    for line in body.split(|&b| b == b'\n') {
        // A duplicate transport field would copy the same digest once per
        // occurrence. Sig is deliberately repeatable and stays byte-identical.
        let (slot, name) = match field_key(line) {
            Some(b"NarHash") => (&mut nar_hash, "NarHash"),
            Some(b"NarSize") => (&mut nar_size_raw, "NarSize"),
            Some(b"Compression") => (&mut compression, "Compression"),
            Some(b"URL") => (&mut url, "URL"),
            Some(b"FileHash") => (&mut filehash, "FileHash"),
            Some(b"FileSize") => (&mut filesize, "FileSize"),
            _ => continue,
        };
        let value = field_value(line, name.as_bytes()).expect("matched field name");
        if slot.replace(value).is_some() {
            return Err(RewriteError::DuplicateField(name));
        }
    }

    let nar_hash = nar_hash.ok_or(RewriteError::MissingField("NarHash"))?;
    let nar_size_raw = nar_size_raw.ok_or(RewriteError::MissingField("NarSize"))?;
    if url.is_none() {
        return Err(RewriteError::MissingField("URL"));
    }
    let compression = compression.ok_or(RewriteError::MissingField("Compression"))?;

    // `Compression: none` narinfos may LEGITIMATELY omit FileHash/FileSize: Nix's
    // narinfo reader defaults `FileHash := NarHash` and `FileSize := NarSize` when
    // absent, and for an UNCOMPRESSED nar those defaults are exactly what the raw
    // bytes hash to and measure - the served file IS the raw nar (module docs
    // "Fail-fast" + "The rewrite"). So requiring FileHash/FileSize here would
    // OVER-REJECT a valid, p2p-serveable narinfo, silently disabling the p2p path
    // for that whole class (TASK-220). Such a narinfo needs no FileHash/FileSize
    // LINE in the output either: the client re-derives the same NarHash/NarSize
    // defaults and verifies them against the raw bytes we serve, so pass 2 simply
    // leaves the absent lines absent.
    //
    // For a COMPRESSED narinfo the two units GENUINELY DIFFER - FileHash/FileSize
    // describe the COMPRESSED transport, NarHash/NarSize the UNCOMPRESSED nar (the
    // recurring unit trap). We therefore keep requiring them for compressed input:
    // a compressed narinfo missing them is not raw-rewritable and is served
    // verbatim rather than defaulted (which would emit the wrong compressed-unit
    // transport). The determination is on the AUTHORITATIVE `Compression:` value,
    // never inferred from the URL suffix.
    let is_uncompressed = ascii_trim(compression) == b"none";
    if filehash.is_none() && !is_uncompressed {
        return Err(RewriteError::MissingField("FileHash"));
    }
    if filesize.is_none() && !is_uncompressed {
        return Err(RewriteError::MissingField("FileSize"));
    }

    let nar_hash = ascii_trim(nar_hash);
    // Hashes use an ASCII encoding. Reject non-ASCII padding that a
    // Unicode-trimming verifier could otherwise discard before checking.
    if !nar_hash.is_ascii() || nar_hash.len() > crate::catalog::MAX_NAR_HASH_BYTES {
        return Err(RewriteError::MalformedNarHash(
            "<invalid encoding or length>".into(),
        ));
    }
    let nar_hash = std::str::from_utf8(nar_hash)
        .map_err(|_| RewriteError::MalformedNarHash("<non-utf8>".to_string()))?
        .to_string();
    let nar_size: u64 = std::str::from_utf8(ascii_trim(nar_size_raw))
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| RewriteError::MalformedNarSize("<invalid size>".into()))?;

    // The URL token is derived from the SIGNED NarHash: strip an `algo:` prefix
    // (`sha256:<base32>` -> `<base32>`) to get the digest, then `.nar`. This is
    // exactly the token an already-`none` narinfo uses, so the rewrite converges
    // onto Nix's canonical uncompressed form and the token correlates to NarHash.
    let url_token =
        raw_url_token(&nar_hash).ok_or_else(|| RewriteError::MalformedNarHash(nar_hash.clone()))?;

    // Pass 2: re-emit, substituting only the four transport lines. `split_inclusive`
    // keeps each line's terminator so a non-rewritten line is copied byte-for-byte
    // (any `\r\n`, the final missing newline, all preserved), and a rewritten line
    // reuses its own original terminator.
    // Only the URL and FileHash can each add a digest. Reserve their
    // bounded growth plus room for labels, scope, compression and u64 size.
    let limit = (body.len() + 2 * crate::catalog::MAX_NAR_HASH_BYTES + 128)
        .min(crate::source::MAX_NARINFO_BYTES);
    let mut out = Vec::with_capacity(limit);
    for seg in body.split_inclusive(|&b| b == b'\n') {
        let (line, term) = split_terminator(seg);
        // The allowlist GATES the rewrite: a line is replaced ONLY if its field
        // name is in REWRITE_ALLOWLIST. Combined with the test proving
        // REWRITE_ALLOWLIST is disjoint from SIGNED_FIELDS, this makes it
        // structurally impossible for `to_raw` to alter a signed field - the
        // allowlist is the single source of truth for "what may change", not a
        // decorative constant. A line whose name is not allowlisted (StorePath,
        // NarHash, References, Deriver, CA, Sig, unknown X-* fields, blanks) is
        // copied byte-for-byte.
        let replacement =
            field_key(line)
                .filter(|key| is_allowlisted(key))
                .and_then(|key| match key {
                    b"URL" => Some(format!("URL: nar/{prefix}{url_token}")),
                    b"Compression" => Some("Compression: none".to_string()),
                    b"FileHash" => Some(format!("FileHash: {nar_hash}")),
                    b"FileSize" => Some(format!("FileSize: {nar_size}")),
                    // Allowlisted but with no raw-form rule: leave verbatim rather than
                    // drop it. Unreachable while the allowlist is exactly the four above.
                    _ => None,
                });
        let added = replacement
            .as_ref()
            .map_or(seg.len(), |s| s.len() + term.len());
        if out.len() + added > limit {
            return Err(RewriteError::TooLarge);
        }
        match replacement {
            Some(new_line) => {
                out.extend_from_slice(new_line.as_bytes());
                out.extend_from_slice(term);
            }
            None => out.extend_from_slice(seg),
        }
    }

    Ok(RawRewrite {
        body: out,
        url_token,
        nar_hash,
        nar_size,
    })
}

/// True iff `key` is in [`REWRITE_ALLOWLIST`], the single gate controlling
/// which narinfo fields [`to_raw`] may rewrite.
fn is_allowlisted(key: &[u8]) -> bool {
    REWRITE_ALLOWLIST.iter().any(|f| f.as_bytes() == key)
}

/// True if `line` is exactly `Key:...` (the field name followed by a colon).
/// `Key` carries no colon; the colon is checked here so `URLL:` never matches
/// `URL` and `FileSize`/`FileHash` never cross-match.
fn is_field(line: &[u8], key: &[u8]) -> bool {
    line.len() > key.len() && line.starts_with(key) && line[key.len()] == b':'
}

/// The value bytes after `Key:` (still possibly leading-space-padded), or `None`
/// if `line` is not that field.
fn field_value<'a>(line: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    is_field(line, key).then(|| &line[key.len() + 1..])
}

/// The field name (bytes before the first `:`), or `None` for a line with no
/// colon (blank or malformed). Used to gate the pass-2 rewrite by the allowlist.
fn field_key(line: &[u8]) -> Option<&[u8]> {
    line.iter().position(|&b| b == b':').map(|i| &line[..i])
}

/// Split a `split_inclusive('\n')` segment into (line-without-terminator,
/// terminator). The terminator is `\r\n`, `\n`, or empty (final line with no
/// trailing newline). Reusing the exact terminator keeps byte-fidelity.
fn split_terminator(seg: &[u8]) -> (&[u8], &[u8]) {
    if let Some(rest) = seg.strip_suffix(b"\r\n") {
        (rest, &seg[rest.len()..])
    } else if let Some(rest) = seg.strip_suffix(b"\n") {
        (rest, &seg[rest.len()..])
    } else {
        (seg, &seg[seg.len()..])
    }
}

/// Trim leading/trailing ASCII whitespace (space, `\t`, `\r`) from a value slice.
fn ascii_trim(bytes: &[u8]) -> &[u8] {
    let start = bytes.iter().position(|b| !b.is_ascii_whitespace());
    let end = bytes.iter().rposition(|b| !b.is_ascii_whitespace());
    match (start, end) {
        (Some(s), Some(e)) => &bytes[s..=e],
        _ => &[],
    }
}

/// The serving-layer policy that decides WHEN [`to_raw`] runs: will the daemon
/// serve this NarHash's RAW nar itself (from a peer or a local dump)?
///
/// MUST be coupled with a raw-capable [`crate::source::NarSource`]: returning
/// `true` while the NAR path can only fetch the COMPRESSED upstream would hand the
/// client a raw narinfo the daemon cannot back. See the module docs' peer-miss
/// section. The wave-1 default is [`NoRawServe`].
///
/// ASYNC because the decision is fundamentally an AVAILABILITY question, and for a
/// decentralized backend "is this raw NAR reachable?" is a NETWORK probe, not a
/// static lookup (TASK-164). The iroh path answers it from a CONFIGURED claim set
/// ([`AllowlistRawServe`], a pure in-memory `HashSet` read that never awaits); the
/// libp2p path answers it by probing the SAME kad `find_providers` its fetch uses
/// (`crate::source_libp2p::Libp2pRawServe`), so the narinfo-rewrite decision and the
/// NAR serve agree by construction rather than by two independent guesses. The pure
/// rewrite itself ([`to_raw`]) stays a synchronous, side-effect-free function; only
/// this POLICY seam is async.
#[async_trait]
pub trait RawServeDecision: Send + Sync {
    /// `true` iff the daemon will serve `nar_hash`'s raw nar, so its narinfo
    /// should be rewritten to raw transport fields.
    async fn will_serve_raw(&self, nar_hash: &str) -> bool;

    /// As [`will_serve_raw`](Self::will_serve_raw), knowing the signed NarSize, so a decision
    /// can compare the expected transfer time from a peer with the upstream's (TASK-337).
    async fn will_serve_raw_sized(&self, nar_hash: &str, _nar_size: u64) -> bool {
        self.will_serve_raw(nar_hash).await
    }
}

/// The wave-1 default: never serve raw, so every narinfo is relayed verbatim and
/// the client fetches the compressed upstream nar (the S2 path). task-41 replaces
/// it with an availability-index-backed decision once a raw NAR source is wired.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoRawServe;

#[async_trait]
impl RawServeDecision for NoRawServe {
    async fn will_serve_raw(&self, _nar_hash: &str) -> bool {
        false
    }
}

/// Compose several raw-serve decisions: serve raw IFF ANY of them says so.
///
/// The integration site (`main.rs::setup_p2p_source`) builds this from the iroh
/// claim allowlist ([`AllowlistRawServe`], static) AND the libp2p dynamic provider
/// probe (`crate::source_libp2p::Libp2pRawServe`), so a libp2p discovery HIT
/// triggers the SAME task-49 narinfo rewrite the iroh claim path gets (TASK-164):
/// a compressed upstream narinfo is rewritten to raw before a real Nix client
/// validates `FileHash`/`Compression` against the raw bytes the daemon serves.
///
/// Short-circuits on the first `true`, so a cheap static allowlist hit never pays
/// for a network probe. Composition (not a monolithic multi-backend decision) keeps
/// each decision independently testable and the ordering owned by the caller.
pub struct AnyRawServe(Vec<Arc<dyn RawServeDecision>>);

impl AnyRawServe {
    /// Serve raw iff any of `decisions` does. An empty set never serves raw (the
    /// same behaviour as [`NoRawServe`]).
    pub fn new(decisions: Vec<Arc<dyn RawServeDecision>>) -> Self {
        Self(decisions)
    }
}

#[async_trait]
impl RawServeDecision for AnyRawServe {
    async fn will_serve_raw(&self, nar_hash: &str) -> bool {
        for decision in &self.0 {
            if decision.will_serve_raw(nar_hash).await {
                return true;
            }
        }
        false
    }

    async fn will_serve_raw_sized(&self, nar_hash: &str, nar_size: u64) -> bool {
        for decision in &self.0 {
            if decision.will_serve_raw_sized(nar_hash, nar_size).await {
                return true;
            }
        }
        false
    }
}

/// The wave-2a decision: serve RAW exactly the NarHashes the daemon has a
/// discovery claim for. A CONFIGURED allowlist (not a DHT) - the same known-peer-set
/// discipline as [`crate::discovery::DirectDiscovery`]. The integration site
/// (`main.rs`) builds BOTH this allowlist and the p2p discovery from the ONE
/// peer/claim config, so a `true` here has a CONFIGURED raw source behind it.
///
/// HONESTY (the trait contract, [`RawServeDecision`], demands a raw-capable source):
/// the coupling is a CONFIGURED guarantee, not a runtime one. If the configured
/// holder is DEAD at request time, an ALREADY-RAW path still falls back to the raw
/// upstream NAR, but a path whose narinfo was rewritten from COMPRESSED to raw has
/// no raw NAR upstream under the rewritten token, so it fails FAIL-CLOSED (a clean
/// error, never wrong bytes) rather than failing over. Closing that (decompress-on-
/// fallback, or health-aware rewrite) is task-43/44; see `scenario_s6_fallback`.
///
/// Keyed on the FULL signed `NarHash` string (`sha256:<base32>`), exactly the form
/// [`crate::catalog::parse_correlation`] hands [`RawServeDecision::will_serve_raw`],
/// so a claim's `NarHash` and the narinfo's `NarHash` agree by construction with no
/// prefix juggling at the boundary.
#[derive(Debug, Default, Clone)]
pub struct AllowlistRawServe {
    hashes: std::collections::HashSet<String>,
}

impl AllowlistRawServe {
    /// Serve raw exactly these `sha256:<base32>` NarHashes.
    pub fn new(hashes: impl IntoIterator<Item = String>) -> Self {
        Self {
            hashes: hashes.into_iter().collect(),
        }
    }
}

#[async_trait]
impl RawServeDecision for AllowlistRawServe {
    async fn will_serve_raw(&self, nar_hash: &str) -> bool {
        // A pure in-memory set read: the CONFIGURED claim set already names every
        // NarHash this node will serve raw, so no network probe (no await) is needed.
        self.hashes.contains(nar_hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Real cache.nixos.org-shaped narinfos (mirrors of the signed test fixtures,
    // inline so the source guard's generated-tree ban is respected). xz/zstd carry a
    // COMPRESSED FileHash/FileSize distinct from NarHash/NarSize - what the rewrite fixes.
    const XZ: &[u8] = b"StorePath: /nix/store/l30jg5xg904s62jvw5znmr682xpr993c-nix-p2p-fixture-app\n\
URL: nar/15m2z8ar1r1jm5x7fqblq4s7438ghdmam396l5kwvc25jq8rzxb7.nar.xz\n\
Compression: xz\n\
FileHash: sha256:15m2z8ar1r1jm5x7fqblq4s7438ghdmam396l5kwvc25jq8rzxb7\n\
FileSize: 260\n\
NarHash: sha256:0pgsb9mjmfj57w1ddmqn9z9667nwbqbnn699j1s1s99jhy6cppsm\n\
NarSize: 408\n\
References: 0a0lslqb6gbqnj6xqjlaljjqg6kgb3wz-nix-p2p-fixture-lib\n\
Deriver: 3135ldqj1kl5wxkrrdnf4dfxiqakjz0z-nix-p2p-fixture-app.drv\n\
Sig: nix-p2p-test-1:Xqf1bjNJ1ReFahm86zY+hv80+7QeJer5V/HjlEAvP39yJEK8w8jHG9WH5lM7mN9WCIbdH/DDx81dmsjVObMqAQ==\n";

    const ZSTD: &[u8] = b"StorePath: /nix/store/n4gcfilnaljqkqsadj7mcwyd6p0rvv0c-nix-p2p-fixture-zstd\n\
URL: nar/1nn8563y6j55y003xjk1bvb1854abmigsas2jgzy4shy0f4vnzpa.nar.zst\n\
Compression: zstd\n\
FileHash: sha256:1nn8563y6j55y003xjk1bvb1854abmigsas2jgzy4shy0f4vnzpa\n\
FileSize: 524649\n\
NarHash: sha256:176pix3424bx7179g5c2b0x341lb4p5hgc03zizqnfc44fns9q8p\n\
NarSize: 524808\n\
References: \n\
Deriver: mgy4bw14lvwv27iwv74f5ghyvlmjp82j-nix-p2p-fixture-zstd.drv\n\
Sig: nix-p2p-test-1:On4YXNoll3VP1i/qoUvK1sNPKX4SMCyfzESqVh6AE0E3S72ZpGQrKT3f42qb5MSTq+AGCDFybpC4nfyYfHLKDQ==\n";

    // Already-raw: URL is nar/<narhash>.nar, FileHash==NarHash, FileSize==NarSize.
    const NONE: &[u8] = b"StorePath: /nix/store/0a0lslqb6gbqnj6xqjlaljjqg6kgb3wz-nix-p2p-fixture-lib\n\
URL: nar/06rgb4vfjsg365xwwdjz12qhjnvg3w0agfvyqfp977hp3yk2bczb.nar\n\
Compression: none\n\
FileHash: sha256:06rgb4vfjsg365xwwdjz12qhjnvg3w0agfvyqfp977hp3yk2bczb\n\
FileSize: 66048\n\
NarHash: sha256:06rgb4vfjsg365xwwdjz12qhjnvg3w0agfvyqfp977hp3yk2bczb\n\
NarSize: 66048\n\
References: \n\
Deriver: g7hlrj8ys2w9i9d9zm6v4zxw7hpws0a7-nix-p2p-fixture-lib.drv\n\
Sig: nix-p2p-test-1:kvRtCi6KujoW6x7esqgP8QdiaaVX4OL1beI/xmfobVHzM/tSSqmy7jcnI7QDognLkmkwaSgA6vraWOYN0kiICw==\n";

    /// Collect (key, value) for every `Key: value` line, keyed on the field name.
    fn fields(body: &[u8]) -> Vec<(String, String)> {
        String::from_utf8(body.to_vec())
            .unwrap()
            .lines()
            .filter_map(|l| {
                l.split_once(": ")
                    .map(|(k, v)| (k.to_string(), v.to_string()))
            })
            .collect()
    }

    fn value(body: &[u8], key: &str) -> Option<String> {
        fields(body)
            .into_iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    #[test]
    fn allowlist_never_touches_signed_fields() {
        // Now BITES: the allowlist is populated. A signed field sneaking in fails.
        for field in REWRITE_ALLOWLIST {
            assert!(
                !SIGNED_FIELDS.contains(field),
                "allowlist entry {field:?} is a signed field - rewriting it breaks verification"
            );
        }
    }

    #[test]
    fn allowlist_is_exactly_the_four_transport_fields() {
        assert_eq!(
            REWRITE_ALLOWLIST,
            &["Compression", "URL", "FileHash", "FileSize"]
        );
    }

    #[test]
    fn xz_rewrite_describes_the_raw_nar() {
        let rw = to_raw(XZ).unwrap();
        // Transport fields now describe the RAW nar.
        assert_eq!(value(&rw.body, "Compression").as_deref(), Some("none"));
        assert_eq!(
            value(&rw.body, "URL").as_deref(),
            Some("nar/0pgsb9mjmfj57w1ddmqn9z9667nwbqbnn699j1s1s99jhy6cppsm.nar")
        );
        // FileHash == NarHash (sha256 of the raw nar) - the unit trap's safe side.
        assert_eq!(
            value(&rw.body, "FileHash"),
            value(&rw.body, "NarHash"),
            "for Compression: none the served file IS the raw nar, so FileHash == NarHash"
        );
        // FileSize == NarSize (RAW size), NOT the upstream compressed 260.
        assert_eq!(value(&rw.body, "FileSize").as_deref(), Some("408"));
        assert_eq!(value(&rw.body, "NarSize").as_deref(), Some("408"));
        assert_ne!(
            value(&rw.body, "FileSize").as_deref(),
            Some("260"),
            "FileSize must be the RAW size, never the compressed transfer size"
        );
        // The carried correlation.
        assert_eq!(rw.nar_size, 408);
        assert_eq!(
            rw.nar_hash,
            "sha256:0pgsb9mjmfj57w1ddmqn9z9667nwbqbnn699j1s1s99jhy6cppsm"
        );
        assert_eq!(
            rw.url_token,
            "0pgsb9mjmfj57w1ddmqn9z9667nwbqbnn699j1s1s99jhy6cppsm.nar"
        );
    }

    #[test]
    fn zstd_rewrite_uses_raw_size_not_compressed() {
        let rw = to_raw(ZSTD).unwrap();
        assert_eq!(value(&rw.body, "Compression").as_deref(), Some("none"));
        assert_eq!(value(&rw.body, "FileSize").as_deref(), Some("524808")); // NarSize
        assert_ne!(value(&rw.body, "FileSize").as_deref(), Some("524649")); // not compressed
        assert_eq!(value(&rw.body, "FileHash"), value(&rw.body, "NarHash"));
    }

    #[test]
    fn signed_fields_are_byte_identical_and_only_transport_lines_change() {
        for input in [XZ, ZSTD, NONE] {
            let rw = to_raw(input).unwrap();
            let before = fields(input);
            let after = fields(&rw.body);
            // Same set of field names, same order, same count.
            let names_before: Vec<&String> = before.iter().map(|(k, _)| k).collect();
            let names_after: Vec<&String> = after.iter().map(|(k, _)| k).collect();
            assert_eq!(
                names_before, names_after,
                "no field added, removed or reordered"
            );
            for ((k, vb), (_, va)) in before.iter().zip(after.iter()) {
                if SIGNED_FIELDS.contains(&k.as_str()) {
                    assert_eq!(vb, va, "signed field {k} must be byte-identical");
                }
            }
            // The ONLY lines that changed are transport lines.
            for ((k, vb), (_, va)) in before.iter().zip(after.iter()) {
                if vb != va {
                    assert!(
                        REWRITE_ALLOWLIST.contains(&k.as_str()),
                        "field {k} changed but is not in the rewrite allowlist"
                    );
                }
            }
        }
    }

    #[test]
    fn none_narinfo_rewrite_is_byte_for_byte_identity() {
        // The already-raw form is a fixed point of the rewrite: nothing to change.
        let rw = to_raw(NONE).unwrap();
        assert_eq!(
            rw.body, NONE,
            "an already-Compression:none narinfo must rewrite to itself byte-for-byte"
        );
    }

    #[test]
    fn ca_survives_and_the_changed_set_is_exactly_the_allowlist() {
        // A content-addressed (CA) narinfo carries a signed `CA:` field. It must
        // pass through verbatim, and for an xz input the set of CHANGED field names
        // must equal REWRITE_ALLOWLIST exactly - not a subset that happens to spare
        // the fields these fixtures contain. This is what makes the allowlist the
        // real guard (finding: without it, a future arm rewriting CA would slip a
        // signed field past a subset-only check).
        let ca = b"StorePath: /nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x\n\
URL: nar/deadbeef.nar.xz\n\
Compression: xz\n\
FileHash: sha256:deadbeef\n\
FileSize: 999\n\
NarHash: sha256:cafef00d\n\
NarSize: 42\n\
References: \n\
CA: fixed:r:sha256:1abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmn\n\
Sig: nix-p2p-test-1:BBBB==\n";
        let rw = to_raw(ca).unwrap();
        let before = fields(ca);
        let after = fields(&rw.body);
        // CA (a signed field) is byte-identical.
        assert_eq!(value(&rw.body, "CA"), value(ca, "CA"));
        // The changed field-name SET equals the allowlist exactly.
        let mut changed: Vec<&str> = before
            .iter()
            .zip(after.iter())
            .filter(|((_, vb), (_, va))| vb != va)
            .map(|((k, _), _)| k.as_str())
            .collect();
        changed.sort_unstable();
        let mut allow: Vec<&str> = REWRITE_ALLOWLIST.to_vec();
        allow.sort_unstable();
        assert_eq!(
            changed, allow,
            "an xz rewrite changes EXACTLY the allowlist"
        );
    }

    #[test]
    fn gnarly_narinfo_keeps_unknown_fields_and_multiple_sigs() {
        let gnarly = b"Sig: cache.nixos.org-1:AAAA==\n\
StorePath: /nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x\n\
X-Unknown-Field: whatever: with: colons\n\
URL: nar/deadbeef.nar.xz\n\
Compression: xz\n\
FileHash: sha256:deadbeef\n\
FileSize: 999\n\
NarHash: sha256:cafef00d\n\
NarSize: 42\n\
References: \n\
Sig: nix-p2p-test-1:BBBB==\n";
        let rw = to_raw(gnarly).unwrap();
        let text = String::from_utf8(rw.body.clone()).unwrap();
        // Both Sig lines and the unknown field survive verbatim.
        assert!(text.contains("Sig: cache.nixos.org-1:AAAA=="));
        assert!(text.contains("Sig: nix-p2p-test-1:BBBB=="));
        assert!(text.contains("X-Unknown-Field: whatever: with: colons"));
        // Transport fields rewritten to raw.
        assert_eq!(value(&rw.body, "Compression").as_deref(), Some("none"));
        assert_eq!(value(&rw.body, "URL").as_deref(), Some("nar/cafef00d.nar"));
        assert_eq!(
            value(&rw.body, "FileHash").as_deref(),
            Some("sha256:cafef00d")
        );
        assert_eq!(value(&rw.body, "FileSize").as_deref(), Some("42"));
    }

    #[test]
    fn crlf_line_endings_are_preserved_on_untouched_lines() {
        let crlf = b"StorePath: /nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x\r\n\
URL: nar/x.nar.xz\r\n\
Compression: xz\r\n\
FileHash: sha256:x\r\n\
FileSize: 9\r\n\
NarHash: sha256:abc\r\n\
NarSize: 3\r\n\
References: \r\n\
Sig: k:AAAA==\r\n";
        let rw = to_raw(crlf).unwrap();
        let text = String::from_utf8(rw.body).unwrap();
        // Signed lines keep their CRLF exactly.
        assert!(text.contains("StorePath: /nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x\r\n"));
        assert!(text.contains("Sig: k:AAAA==\r\n"));
        // Rewritten line keeps CRLF too.
        assert!(text.contains("Compression: none\r\n"));
    }

    #[test]
    fn a_tampered_narhash_flows_through_and_drags_filehash_with_it() {
        // Unit-level complement to the real-nix mutate-signed bite: the rewrite
        // never "repairs" a tampered signed field. A mutated NarHash is emitted
        // verbatim (so its Sig no longer verifies) AND the derived FileHash follows
        // it - the rewrite cannot manufacture a signature-valid narinfo from a
        // tampered one. Real nix rejection is proven in scripts/check-rewrite-realnix.py.
        let mut tampered = XZ.to_vec();
        // Flip one base32 char of the NarHash digest.
        let orig = b"NarHash: sha256:0pgsb9mjmfj57w1ddmqn9z9667nwbqbnn699j1s1s99jhy6cppsm";
        let bad = b"NarHash: sha256:1pgsb9mjmfj57w1ddmqn9z9667nwbqbnn699j1s1s99jhy6cppsm";
        let pos = tampered
            .windows(orig.len())
            .position(|w| w == orig)
            .expect("NarHash line present");
        tampered[pos..pos + orig.len()].copy_from_slice(bad);

        let rw = to_raw(&tampered).unwrap();
        assert_eq!(
            value(&rw.body, "NarHash").as_deref(),
            Some("sha256:1pgsb9mjmfj57w1ddmqn9z9667nwbqbnn699j1s1s99jhy6cppsm"),
            "tampered NarHash is emitted verbatim, not silently corrected"
        );
        assert_eq!(
            value(&rw.body, "FileHash"),
            value(&rw.body, "NarHash"),
            "FileHash still tracks NarHash - no signature-valid narinfo is fabricated"
        );
    }

    #[test]
    fn missing_required_field_is_unrewritable() {
        let no_narhash = b"StorePath: /nix/store/x\nURL: nar/a.nar.xz\nCompression: xz\n\
FileHash: sha256:a\nFileSize: 1\nNarSize: 2\nReferences: \n";
        assert_eq!(
            to_raw(no_narhash),
            Err(RewriteError::MissingField("NarHash"))
        );

        let no_url = b"StorePath: /nix/store/x\nCompression: xz\nFileHash: sha256:a\n\
FileSize: 1\nNarHash: sha256:abc\nNarSize: 2\nReferences: \n";
        assert_eq!(to_raw(no_url), Err(RewriteError::MissingField("URL")));

        let no_compression = b"StorePath: /nix/store/x\nURL: nar/a.nar.xz\nFileHash: sha256:a\n\
FileSize: 1\nNarHash: sha256:abc\nNarSize: 2\nReferences: \n";
        assert_eq!(
            to_raw(no_compression),
            Err(RewriteError::MissingField("Compression"))
        );
    }

    #[test]
    fn none_narinfo_without_filehash_or_filesize_rewrites_to_raw() {
        // TASK-220: a `Compression: none` narinfo that OMITS FileHash/FileSize is
        // valid per Nix (each defaults to its nar counterpart) and p2p-serveable as
        // is. BEFORE the fix, to_raw returned MissingField(FileHash), the narinfo was
        // served verbatim, NO correlation was recorded, and the follow-up NAR request
        // fell to the URL-less UpstreamPath - silently disabling p2p. It must now
        // rewrite successfully and carry the SignedNarHash correlation.
        let digest = "06rgb4vfjsg365xwwdjz12qhjnvg3w0agfvyqfp977hp3yk2bczb";
        let none_no_file = format!(
            "StorePath: /nix/store/0a0lslqb6gbqnj6xqjlaljjqg6kgb3wz-nix-p2p-fixture-lib\n\
URL: nar/{digest}.nar\n\
Compression: none\n\
NarHash: sha256:{digest}\n\
NarSize: 66048\n\
References: \n\
Sig: nix-p2p-test-1:kvRtCi6KujoW6x7esqgP8QdiaaVX4OL1beI/xmfobVHzM/tSSqmy7jcnI7QDognLkmkwaSgA6vraWOYN0kiICw==\n"
        );
        let rw = to_raw(none_no_file.as_bytes()).expect(
            "a Compression: none narinfo lacking FileHash/FileSize must be raw-rewritable, \
             not over-rejected",
        );
        // Correlation carries the SIGNED nar identity that dispatches the p2p path.
        assert_eq!(rw.nar_hash, format!("sha256:{digest}"));
        assert_eq!(rw.nar_size, 66048);
        assert_eq!(rw.url_token, format!("{digest}.nar"));
        // No FileHash/FileSize line is FABRICATED: the client re-derives the same
        // NarHash/NarSize defaults and verifies them against the raw bytes served.
        assert_eq!(
            value(&rw.body, "FileHash"),
            None,
            "an absent FileHash stays absent (Nix defaults it to NarHash) - not fabricated"
        );
        assert_eq!(value(&rw.body, "FileSize"), None);
        // The signed nar units are untouched and the transport is uncompressed.
        assert_eq!(
            value(&rw.body, "NarHash").as_deref(),
            Some(format!("sha256:{digest}").as_str())
        );
        assert_eq!(value(&rw.body, "NarSize").as_deref(), Some("66048"));
        assert_eq!(value(&rw.body, "Compression").as_deref(), Some("none"));
    }

    #[test]
    fn compressed_narinfo_missing_filehash_still_errors_no_unit_trap() {
        // TASK-220 deliverable #3: the relaxation is SCOPED to Compression: none.
        // A COMPRESSED narinfo missing FileHash/FileSize must NOT default them to the
        // nar units (FileHash/FileSize describe the COMPRESSED transport, NarHash/
        // NarSize the UNCOMPRESSED nar - the recurring unit trap). It stays an honest
        // MissingField error, so the serving layer relays it verbatim.
        let xz_no_filehash = b"StorePath: /nix/store/x\nURL: nar/a.nar.xz\nCompression: xz\n\
FileSize: 100\nNarHash: sha256:abc\nNarSize: 200\nReferences: \n";
        assert_eq!(
            to_raw(xz_no_filehash),
            Err(RewriteError::MissingField("FileHash")),
            "a COMPRESSED narinfo missing FileHash must error, never default to NarHash"
        );

        let xz_no_filesize = b"StorePath: /nix/store/x\nURL: nar/a.nar.xz\nCompression: xz\n\
FileHash: sha256:a\nNarHash: sha256:abc\nNarSize: 200\nReferences: \n";
        assert_eq!(
            to_raw(xz_no_filesize),
            Err(RewriteError::MissingField("FileSize")),
            "a COMPRESSED narinfo missing FileSize must error, never default to NarSize"
        );
    }

    #[test]
    fn malformed_narsize_is_rejected() {
        let bad = b"StorePath: /nix/store/x\nURL: nar/a.nar.xz\nCompression: xz\n\
FileHash: sha256:a\nFileSize: 1\nNarHash: sha256:abc\nNarSize: not-a-number\nReferences: \n";
        assert!(matches!(
            to_raw(bad),
            Err(RewriteError::MalformedNarSize(_))
        ));
    }

    #[tokio::test]
    async fn no_raw_serve_never_rewrites() {
        assert!(!NoRawServe.will_serve_raw("sha256:anything").await);
    }

    #[tokio::test]
    async fn allowlist_serves_only_configured_hashes() {
        let allow = AllowlistRawServe::new(["sha256:aaa".to_string()]);
        assert!(allow.will_serve_raw("sha256:aaa").await);
        assert!(!allow.will_serve_raw("sha256:bbb").await);
    }

    #[tokio::test]
    async fn any_raw_serve_is_the_or_of_its_decisions() {
        // Empty -> never (same as NoRawServe).
        assert!(!AnyRawServe::new(vec![]).will_serve_raw("sha256:aaa").await);
        // Any member saying yes wins; short-circuits on the first true.
        let yes: Arc<dyn RawServeDecision> =
            Arc::new(AllowlistRawServe::new(["sha256:aaa".to_string()]));
        let no: Arc<dyn RawServeDecision> = Arc::new(NoRawServe);
        let any = AnyRawServe::new(vec![no, yes]);
        assert!(any.will_serve_raw("sha256:aaa").await);
        assert!(!any.will_serve_raw("sha256:zzz").await);
    }

    #[test]
    fn absolute_url_rewrites_only_the_url_line() {
        let body = b"StorePath: /nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x\nURL: nar/1abc.nar.xz\nCompression: xz\nNarHash: sha256:1b2c\nNarSize: 4096\nReferences: \nSig: k:AAA\n";
        let out = absolute_url(body, "https://cache.example");
        let text = String::from_utf8_lossy(&out);
        assert_eq!(
            text,
            "StorePath: /nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x\nURL: https://cache.example/nar/1abc.nar.xz\nCompression: xz\nNarHash: sha256:1b2c\nNarSize: 4096\nReferences: \nSig: k:AAA\n"
        );
        // Nothing to do: already absolute, no URL, a duplicate URL, or no base given.
        assert!(matches!(
            absolute_url(text.as_bytes(), "https://cache.example"),
            Cow::Borrowed(_)
        ));
        assert!(matches!(
            absolute_url(b"StorePath: x\n", "https://c"),
            Cow::Borrowed(_)
        ));
        let dup = b"URL: a\nURL: b\n";
        assert!(matches!(absolute_url(dup, "https://c"), Cow::Borrowed(_)));
        // Leading whitespace on the value survives as the rewrite consumes it.
        let padded = b"URL:   nar/1abc.nar.xz\n";
        let out = absolute_url(padded, "http://u");
        assert!(out.starts_with(b"URL: http://u/nar/1abc.nar.xz"), "{out:?}");
    }

    #[test]
    fn security_sec65_signed_whitespace_cannot_amplify_filehash_rewrites() {
        use crate::public_allowlist::{prove_public, tests::trusted};
        let fixture = std::str::from_utf8(XZ).unwrap();
        let sig = fixture
            .lines()
            .find(|line| line.starts_with("Sig:"))
            .unwrap();
        let multi = format!("{fixture}{sig}\n");
        let control = to_raw(multi.as_bytes()).unwrap();
        prove_public(&control.body, &trusted()).unwrap();
        assert_eq!(
            std::str::from_utf8(&control.body)
                .unwrap()
                .matches(sig)
                .count(),
            2
        );

        // 1 KiB of padding and 128 extra lines keep the old expansion small
        // while exercising a genuine, still-valid signature.
        let mut hostile =
            multi.replace("\nNarSize:", &format!("{}\nNarSize:", "\u{a0}".repeat(512)));
        hostile.push_str(&"FileHash:\n".repeat(128));
        let bytes = hostile.as_bytes();
        prove_public(bytes, &trusted()).unwrap();
        let correlation = crate::catalog::parse_correlation(bytes).unwrap();
        assert_eq!(correlation.nar_hash.as_str(), control.nar_hash);
        if let Ok(rewritten) = to_raw(bytes) {
            assert!(
                rewritten.body.len() <= 4 * bytes.len(),
                "{} bytes expanded to {}",
                bytes.len(),
                rewritten.body.len()
            );
            panic!("accepted ambiguous transport fields");
        }
    }

    #[test]
    fn prop_security_sec65_transport_singletons_and_linear_output() {
        use proptest::prelude::*;
        let fixture = std::str::from_utf8(XZ).unwrap();
        let fields = ["URL", "Compression", "FileHash", "FileSize"];
        let expected = crate::catalog::parse_correlation(XZ).unwrap();
        crate::prop_support::runner()
            .run(
                &(0..fields.len(), 0usize..17, 0usize..129, any::<bool>()),
                |(index, duplicates, padding, scoped)| {
                    let mut input = fixture.replace(
                        "\nNarSize:",
                        &format!("{}\nNarSize:", "\u{a0}".repeat(padding)),
                    );
                    input.push_str(&format!("{}: x\n", fields[index]).repeat(duplicates));
                    let result = to_raw_scoped(input.as_bytes(), scoped);
                    if let Ok(rw) = &result {
                        prop_assert!(rw.body.len() <= 4 * input.len());
                        prop_assert_eq!(rw.nar_hash.as_str(), expected.nar_hash.as_str());
                    }
                    if duplicates > 0 {
                        prop_assert!(result.is_err());
                    } else if padding == 0 {
                        prop_assert!(result.is_ok());
                    }
                    Ok(())
                },
            )
            .unwrap();
    }

    #[test]
    fn prop_adversarial_narinfo_preserves_signed_lines_and_rejects_hostile_sizes() {
        use proptest::prelude::*;
        let bad_size = prop_oneof![
            Just("".to_string()),
            Just("-1".to_string()),
            Just("18446744073709551616".to_string()),
            Just("999999999999999999999".to_string()),
            Just("12 34".to_string()),
            Just("12\x0034".to_string()),
            Just("not-a-size".to_string()),
        ];
        let digest = prop::collection::vec(
            prop::sample::select(vec!['0', '1', 'a', 'b', 'f', 'z']),
            1..=20,
        )
        .prop_map(|cs| cs.into_iter().collect::<String>());
        let compression = prop::sample::select(vec!["xz", "zstd", "none", "bzip2"]);
        let strategy = (
            digest,
            any::<u64>(),
            any::<u64>(),
            compression,
            bad_size,
            prop::collection::vec(any::<u8>(), 0..=128),
        );

        crate::prop_support::runner()
            .run(
                &strategy,
                |(digest, nar_size, file_size, comp, hostile_size, fuzz_bytes)| {
                    // Arbitrary hostile bytes never panic across narinfo parsers.
                    let _ = to_raw(&fuzz_bytes);
                    let _ = apply(&fuzz_bytes);
                    let _ = crate::narinfo_cache::is_well_formed_narinfo(&fuzz_bytes);

                    // Hostile NarSize (overflow, negative, whitespace/NUL smuggling)
                    // is always rejected fail-closed.
                    let hostile_narinfo = format!(
                        "StorePath: /nix/store/0a0lslqb6gbqnj6xqjlaljjqg6kgb3wz-test\n\
                         URL: nar/{digest}.nar.xz\n\
                         Compression: {comp}\n\
                         FileHash: sha256:{digest}\n\
                         FileSize: {file_size}\n\
                         NarHash: sha256:{digest}\n\
                         NarSize: {hostile_size}\n\
                         References: \n\
                         Sig: k:AAAA==\n"
                    );
                    prop_assert!(matches!(
                        to_raw(hostile_narinfo.as_bytes()),
                        Err(RewriteError::MalformedNarSize(_))
                    ));

                    // Valid narinfo rewrite never mutates any signed line and always
                    // emits exact raw transport fields.
                    let valid_narinfo = format!(
                        "StorePath: /nix/store/0a0lslqb6gbqnj6xqjlaljjqg6kgb3wz-test\n\
                         URL: nar/{digest}.nar.{comp}\n\
                         Compression: {comp}\n\
                         FileHash: sha256:0000{digest}\n\
                         FileSize: {file_size}\n\
                         NarHash: sha256:{digest}\n\
                         NarSize: {nar_size}\n\
                         References: 1a0lslqb6gbqnj6xqjlaljjqg6kgb3wz-dep\n\
                         Deriver: 2a0lslqb6gbqnj6xqjlaljjqg6kgb3wz-test.drv\n\
                         Sig: nix-p2p-test-1:BBBB==\n"
                    );
                    let rw = to_raw(valid_narinfo.as_bytes())
                        .map_err(|e| TestCaseError::fail(format!("valid narinfo failed: {e}")))?;
                    prop_assert_eq!(rw.nar_size, nar_size);
                    prop_assert_eq!(rw.nar_hash, format!("sha256:{digest}"));
                    prop_assert_eq!(rw.url_token, format!("{digest}.nar"));

                    for signed in SIGNED_FIELDS {
                        prop_assert_eq!(
                            value(valid_narinfo.as_bytes(), signed),
                            value(&rw.body, signed)
                        );
                    }
                    prop_assert_eq!(value(&rw.body, "Compression"), Some("none".to_string()));
                    prop_assert_eq!(value(&rw.body, "FileSize"), Some(nar_size.to_string()));
                    prop_assert_eq!(value(&rw.body, "FileHash"), value(&rw.body, "NarHash"));
                    Ok(())
                },
            )
            .unwrap();
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    // Allocation-free proof over the gating line-key parser and allowlist predicate.
    // `to_raw`'s full `Vec`/`format!` assembly is covered by the unit tests above and
    // `scripts/check-rewrite-realnix.py`; Kani proves here that no signed field line can
    // ever match `is_allowlisted` or enter the pass-2 replacement branch.
    #[kani::proof]
    #[kani::unwind(24)]
    fn proof_rewrite_allowlist_never_admits_signed_field_lines() {
        let idx: usize = kani::any();
        kani::assume(idx < SIGNED_FIELDS.len());
        let signed_key = SIGNED_FIELDS[idx].as_bytes();

        let val: [u8; 4] = kani::any();
        kani::assume(val[0] != b'\n' && val[0] != b'\r');
        kani::assume(val[1] != b'\n' && val[1] != b'\r');
        kani::assume(val[2] != b'\n' && val[2] != b'\r');
        kani::assume(val[3] != b'\n' && val[3] != b'\r');

        // Build `<SignedField>:<val>` on the stack (max signed key len is 10: "References").
        let mut buf = [0u8; 16];
        let klen = signed_key.len();
        buf[..klen].copy_from_slice(signed_key);
        buf[klen] = b':';
        buf[klen + 1..klen + 5].copy_from_slice(&val);
        let line = &buf[..klen + 5];

        let parsed_key = field_key(line);
        assert_eq!(parsed_key, Some(signed_key));
        assert!(!is_allowlisted(parsed_key.unwrap()));
        assert_eq!(field_value(line, signed_key), Some(val.as_slice()));

        // Arbitrary symbolic key bytes of length <= 11 only pass `is_allowlisted`
        // when they equal one of the four unsigned transport field names.
        let key_buf: [u8; 11] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= key_buf.len());
        let key = &key_buf[..len];
        let expected =
            key == b"Compression" || key == b"URL" || key == b"FileHash" || key == b"FileSize";
        assert_eq!(is_allowlisted(key), expected);
    }
}
