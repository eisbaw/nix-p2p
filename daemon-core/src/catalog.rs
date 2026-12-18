//! In-memory NAR correlation catalog: the minimal "learn NarHash at narinfo
//! time" mechanism the seam needs (PRD prefetch design, smallest honest form).
//!
//! When a narinfo passes through the daemon, the server records the mapping from
//! its `URL:` token to its signed `NarHash:` (+ `NarSize:`) here. When a
//! `GET /nar/<token>` then arrives, the server consults the catalog to build a
//! [`crate::source::NarKey::SignedNarHash`] on a hit - so the signed hash, the
//! wave-2 lookup key, actually flows across the seam on the normal path - or
//! falls back to `UpstreamPath` on a miss.
//!
//! It is a FORWARD map only (`token -> NarHash+NarSize`). There is deliberately
//! NO reverse `NarHash -> token` map: that mapping is one-to-MANY (two narinfos
//! with the same uncompressed NAR but different compression share a NarHash while
//! having different tokens), so a reverse lookup would serve the wrong compressed
//! bytes for a request. Wave-1 delivery instead carries the exact requested token
//! as `upstream_hint` in the `SignedNarHash` key, so `UpstreamHttp` never
//! consults this catalog at all - it fetches the hint verbatim.
//!
//! Scope, stated so the freeze is honest:
//!   * IN-MEMORY and BOUNDED (TASK-373). At most [`CATALOG_MAX_ENTRIES`] tokens live
//!     here; recording past the cap evicts the LEAST-RECENTLY-USED entry, never the
//!     just-recorded one (the disk cache's spare rule). Eviction is safe: an evicted
//!     entry is only a correlation MISS - the server falls back to the persisted
//!     [`CorrelationStore`] and then to `UpstreamPath`, never a wrong serve. The disk
//!     cache (task-8) is where persistence lives.
//!   * NOT a claims index and NOT prefetch scheduling - just the correlation map.
//!     The wave-2 DHT/claims resolution replaces the reverse (hash -> transport)
//!     lookup entirely; this catalog is wave-1's stand-in for it.
//!   * How OFTEN the correlated `SignedNarHash` path actually runs in production
//!     (do not over-read "normal path"): only when the daemon SAW the narinfo
//!     this process lifetime. A WARM Nix client skips the narinfo GET entirely
//!     (30-day client cache, PRD risk 2), so repeat/steady-state paths fall to
//!     `UpstreamPath` until task-8 persists narinfos across restarts. The
//!     correlated path is exercised on first-sight-within-a-lifetime; it is what
//!     PROVES the seam can carry the signed hash, which is the point of the
//!     freeze, not a claim about steady-state hit rate.

use std::collections::{BTreeSet, HashMap};
use std::num::NonZeroUsize;
use std::sync::RwLock;

use async_trait::async_trait;

use crate::source::{NarCompression, NarHash, NarPathToken, NarinfoTransport};

/// What the catalog remembers about one NAR, learned from its narinfo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NarMeta {
    /// Retain the origin policy even after the last peer disconnects.
    pub lan_only: bool,
    pub nar_hash: NarHash,
    /// Signed `NarSize` (uncompressed NAR bytes) - the wave-2 abort bound.
    pub nar_size: u64,
    /// The narinfo's UNSIGNED transport descriptor (`Compression` only - `FileSize`
    /// is deliberately NOT carried, see [`NarinfoTransport`]) - so the HTTP-delivery
    /// path bounds the on-wire body in the right unit (TASK-25).
    pub transport: NarinfoTransport,
    /// The signed `StorePath: /nix/store/<hash>-<name>` this narinfo describes, when the
    /// narinfo carried an unambiguous one (TASK-77 announce-after-fetch). It is the path
    /// the LOCAL nix realises this NAR to, so a node that fetched it can - once the store
    /// materialises the path - regenerate the raw NAR from `/nix/store` on demand and
    /// announce itself a holder (TASK-61 arm-a: no blob at rest, the store IS the copy).
    ///
    /// IN-MEMORY ONLY: this is never written to the persisted narinfo cache's INDEX (the
    /// `.nic` files already hold the verbatim narinfo, so this adds no on-disk store-path
    /// exposure the allowlist's "no StorePath on disk" invariant does not already carry);
    /// a cold-memory node simply re-derives it from the cached narinfo body on the next
    /// correlation. `None` when the narinfo lacked a `StorePath` or carried a duplicated
    /// (ambiguous) one - announce-after-fetch then simply does not fire for that NAR
    /// (fail-safe: no store path, no holder claim).
    pub store_path: Option<String>,
}

/// A PERSISTED correlation source consulted on an in-memory catalog miss.
///
/// task-4 froze the seam with an in-memory [`NarCatalog`] populated at
/// narinfo-serve time; its honest limit was that a WARM Nix client skips the
/// narinfo GET, so after a daemon restart a bare `GET /nar/<token>` had no
/// correlation and fell back to `UpstreamPath`. task-8 closes that: the narinfo
/// disk cache implements this trait, deriving `token -> (NarHash, NarSize)` from
/// the persisted (byte-verbatim) narinfos, so the daemon can still dispatch
/// `SignedNarHash` from a cold-in-memory-but-warm-on-disk state.
///
/// FORWARD-ONLY (`token -> meta`), like [`NarCatalog`]: a NAR request has the
/// token and needs the hash. The lossy reverse map is deliberately not revived.
///
/// ASYNC (TASK-28): the disk-backed implementation re-reads and re-parses a
/// `.nic` file, which is blocking `std::fs`. Making the trait method `async` lets
/// that impl push the read onto `spawn_blocking` so a `/nar/<token>` request never
/// stalls a Tokio worker on a slow disk. In-memory implementations (e.g.
/// [`NullCorrelation`]) simply return without awaiting anything.
#[async_trait]
pub trait CorrelationStore: Send + Sync {
    /// The correlation persisted for this URL token, if any.
    async fn meta_for_token(&self, token: &str) -> Option<NarMeta>;
}

/// A [`CorrelationStore`] that knows nothing - the default when no persistent
/// narinfo cache is wired (pure-upstream daemon, and the fake-source tests that
/// do not exercise persistence). A miss here just yields the `UpstreamPath`
/// fallback, exactly as before task-8.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullCorrelation;

#[async_trait]
impl CorrelationStore for NullCorrelation {
    async fn meta_for_token(&self, _token: &str) -> Option<NarMeta> {
        None
    }
}

/// Live-entry cap for the in-memory catalog: [`NarCatalog`] holds at most this many
/// tokens before the least-recently-used entry is evicted. Deliberately EQUAL to the
/// narinfo disk cache's [`crate::narinfo_cache::DEFAULT_MAX_ENTRIES`] - the two caches
/// learn from the same narinfo stream, so sizing them together keeps the in-memory
/// correlation and the on-disk narinfos in step; a token evicted from memory is only
/// a re-parse away via the persisted [`CorrelationStore`].
pub const CATALOG_MAX_ENTRIES: usize = crate::narinfo_cache::DEFAULT_MAX_ENTRIES;

/// Forward token -> signed-NarHash+NarSize map, learned as narinfos pass through.
/// FORWARD-ONLY on purpose: see the module docs for why there is no reverse map.
/// BOUNDED (TASK-373): at most `max_entries` live tokens (default
/// [`CATALOG_MAX_ENTRIES`]); recording past the cap evicts the least-recently-used
/// entry, never the just-recorded one. Eviction is safe - see the module docs.
#[derive(Debug)]
pub struct NarCatalog {
    /// Integer COUNT cap on live entries; eviction keeps `by_token.len()` at or
    /// below this (same shape as the disk cache's `max_entries`).
    max_entries: NonZeroUsize,
    inner: RwLock<Inner>,
}

impl Default for NarCatalog {
    fn default() -> Self {
        NarCatalog::with_max_entries(
            NonZeroUsize::new(CATALOG_MAX_ENTRIES).expect("CATALOG_MAX_ENTRIES is nonzero"),
        )
    }
}

#[derive(Debug, Default)]
struct Inner {
    /// Monotonic recency counter: strictly increasing, larger = more recent.
    tick: u64,
    /// URL token -> (signed NarHash, NarSize, ...) plus the entry's LRU tick. The
    /// server reads this at nar-request time to decide `SignedNarHash` vs
    /// `UpstreamPath` and to attach the signed hash to the request.
    by_token: HashMap<String, (NarMeta, u64)>,
    /// `(tick, token)` for every live entry, ordered oldest-first - the LRU view
    /// eviction pops from.
    lru: BTreeSet<(u64, String)>,
}

impl Inner {
    /// Insert or refresh `token` as the most-recently-used entry, installing `meta`.
    /// Keeps `by_token` and `lru` in step: one live entry has exactly one LRU node
    /// (the old node, if any, is removed first).
    fn touch(&mut self, token: &str, meta: NarMeta) {
        if let Some((_, old_tick)) = self.by_token.get(token) {
            self.lru.remove(&(*old_tick, token.to_string()));
        }
        self.tick += 1;
        self.lru.insert((self.tick, token.to_string()));
        self.by_token.insert(token.to_string(), (meta, self.tick));
    }
}

impl NarCatalog {
    pub fn new() -> Self {
        NarCatalog::default()
    }

    /// Build a catalog with an explicit live-entry cap (the test seam; `new()`
    /// applies [`CATALOG_MAX_ENTRIES`]).
    pub fn with_max_entries(max_entries: NonZeroUsize) -> Self {
        NarCatalog {
            max_entries,
            inner: RwLock::new(Inner::default()),
        }
    }

    /// Record the correlation learned from a narinfo. Idempotent: re-seeing the
    /// same narinfo overwrites with identical data - and REFRESHES the entry's
    /// recency, so a re-requested token is not the next eviction victim.
    pub fn record(
        &self,
        token: NarPathToken,
        nar_hash: NarHash,
        nar_size: u64,
        transport: NarinfoTransport,
        store_path: Option<String>,
    ) {
        self.record_meta(
            token,
            NarMeta {
                nar_hash,
                nar_size,
                transport,
                store_path,
                lan_only: false,
            },
        );
    }

    pub(crate) fn record_meta(&self, token: NarPathToken, meta: NarMeta) {
        if !fits_correlation(
            token.as_str(),
            meta.nar_hash.as_str(),
            meta.store_path.as_deref(),
        ) {
            return;
        }
        let key = token.as_str().to_string();
        let mut inner = self.inner.write().expect("catalog lock poisoned");
        inner.touch(&key, meta);
        // Evict the least-recently-used entries while over the cap. The
        // just-recorded token is never a victim (the disk cache's spare rule):
        // the newest always survives its own eviction pass, and an evicted entry
        // is only a correlation MISS (persisted store, then `UpstreamPath`).
        while inner.by_token.len() > self.max_entries.get() {
            let Some(victim) = inner.lru.iter().find(|(_, t)| t.as_str() != key).cloned() else {
                break; // only the spared (just-recorded) entry remains
            };
            inner.lru.remove(&victim);
            inner.by_token.remove(&victim.1);
        }
    }

    /// Look up what a narinfo told us about this URL token, if we saw it. A hit
    /// REFRESHES the entry's recency, so a re-requested token survives later
    /// evictions (true LRU: reads count as uses, like records).
    pub fn meta_for_token(&self, token: &str) -> Option<NarMeta> {
        let mut inner = self.inner.write().expect("catalog lock poisoned");
        let meta = inner.by_token.get(token)?.0.clone();
        inner.touch(token, meta.clone());
        Some(meta)
    }
}

/// The correlation a narinfo yields: the token to key on, the signed identity +
/// size, and the UNSIGNED transport descriptor the HTTP-delivery path needs to
/// bound the on-wire body in the right unit (TASK-25).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Correlation {
    /// `URL:` with any leading `nar/` stripped - the `/nar/<token>` key.
    pub token: NarPathToken,
    /// Signed `NarHash:` (trust anchor / p2p lookup key).
    pub nar_hash: NarHash,
    /// Signed `NarSize:` (UNCOMPRESSED NAR bytes).
    pub nar_size: u64,
    /// UNSIGNED transport descriptor - the AUTHORITATIVE `Compression:` (raw-vs-compressed).
    pub transport: NarinfoTransport,
    /// The signed `StorePath:` line, when present and unambiguous - the local `/nix/store`
    /// path this NAR realises to (TASK-77). `None` if absent or DUPLICATED (ambiguous). It
    /// is carried for announce-after-fetch only; the mandatory correlation trio
    /// (`URL`/`NarHash`/`NarSize`) is unaffected by its presence.
    pub store_path: Option<String>,
}

/// Parse the correlation out of a narinfo body. Returns `None` (recording skipped)
/// unless the MANDATORY trio `URL`/`NarHash`/`NarSize` are all present and
/// well-formed - a malformed narinfo simply falls back to `UpstreamPath` on its NAR
/// request, which is safe.
///
/// The UNSIGNED `Compression` is parsed into [`Correlation::transport`] but is NOT
/// mandatory: absent, unparseable, or DUPLICATED it degrades to `NarCompression::Unknown`
/// (fail-safe to NOT-raw, so the uncompressed NarSize is never applied to a
/// possibly-compressed on-wire body) - it does NOT reject the whole correlation, because
/// the signed trio still lets the normal SignedNarHash path work. `Compression` is the
/// AUTHORITATIVE raw-vs-compressed signal (TASK-25); the daemon must never re-derive it
/// from the URL suffix (a spec-valid narinfo may be `URL: nar/x.nar` + `Compression: xz`).
/// The unsigned `FileSize:` of a narinfo (the on-wire bytes of its NAR file): first
/// occurrence, `None` when absent, unparseable or duplicated.
pub fn file_size(body: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(body);
    let mut values = text.lines().filter_map(|l| l.strip_prefix("FileSize:"));
    let first = values.next()?.trim().parse().ok()?;
    values.next().is_none().then_some(first)
}

// Bound every retained string before copying. The sidecar stores both the
// upstream token and a synthetic digest plus ".nar" on the same line.
pub(crate) const MAX_TOKEN_BYTES: usize = 320;
pub(crate) const MAX_NAR_HASH_BYTES: usize = 120;
const MAX_STORE_PATH_BYTES: usize = 1024;

fn fits_correlation(token: &str, hash: &str, path: Option<&str>) -> bool {
    token.len() <= MAX_TOKEN_BYTES
        && hash.len() <= MAX_NAR_HASH_BYTES
        && path.is_none_or(|s| s.len() <= MAX_STORE_PATH_BYTES)
}

pub fn parse_correlation(body: &[u8]) -> Option<Correlation> {
    let text = String::from_utf8_lossy(body);
    // FIRST-occurrence, DUPLICATE-REJECTING for the SIGNED trio - the SAME canonical field
    // rule as the publication proof (`public_allowlist::field`), so correlation and proof
    // can never disagree about which value a field carries (the first-vs-last split codex
    // flagged). A duplicated signed field is ambiguous -> no correlation (safe
    // `UpstreamPath` fallback). A duplicated Compression degrades to Unknown (below).
    let mut url: Option<&str> = None;
    let mut nar_hash: Option<&str> = None;
    let mut nar_size_str: Option<&str> = None;
    let mut compression: Option<&str> = None;
    let mut compression_dup = false;
    let mut store_path: Option<&str> = None;
    let mut store_path_dup = false;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("StorePath:") {
            // First-occurrence; a DUPLICATED StorePath is ambiguous (which one did the
            // signature cover?) so it drops to `None` below rather than picking one -
            // announce-after-fetch then does not fire (fail-safe). It never rejects the
            // whole correlation: the signed trio still drives the normal SignedNarHash path.
            if store_path.is_some() {
                store_path_dup = true;
            } else {
                store_path = Some(value.trim());
            }
        } else if let Some(value) = line.strip_prefix("URL:") {
            if url.is_some() {
                return None;
            }
            url = Some(value.trim());
        } else if let Some(value) = line.strip_prefix("NarHash:") {
            if nar_hash.is_some() {
                return None;
            }
            nar_hash = Some(value.trim());
        } else if let Some(value) = line.strip_prefix("NarSize:") {
            if nar_size_str.is_some() {
                return None;
            }
            nar_size_str = Some(value.trim());
        } else if let Some(value) = line.strip_prefix("Compression:") {
            if compression.is_some() {
                compression_dup = true;
            } else {
                compression = Some(value.trim());
            }
        }
    }
    let url = url?;
    let nar_hash = nar_hash?;
    let nar_size = nar_size_str?.parse::<u64>().ok()?;
    let token = url.strip_prefix("nar/").unwrap_or(url);
    if !fits_correlation(token, nar_hash, store_path) {
        return None;
    }

    // AUTHORITATIVE raw-vs-compressed (TASK-25): `Compression: none` is raw; any other
    // value is compressed; absent or DUPLICATED (ambiguous) is Unknown -> NOT raw, so the
    // signed NarSize is never applied to the on-wire body. Never inferred from the suffix.
    let compression = if compression_dup {
        NarCompression::Unknown
    } else {
        match compression {
            Some("none") => NarCompression::Raw,
            Some(_) => NarCompression::Compressed,
            None => NarCompression::Unknown,
        }
    };

    // A duplicated (ambiguous) StorePath drops to `None`: announce-after-fetch fires only
    // on an unambiguous signed store path.
    let store_path = if store_path_dup {
        None
    } else {
        store_path.map(|s| s.to_string())
    };

    Some(Correlation {
        token: NarPathToken::new(token),
        nar_hash: NarHash::new(nar_hash),
        nar_size,
        transport: NarinfoTransport { compression },
        store_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NARINFO: &[u8] = b"StorePath: /nix/store/aaaa-x\n\
URL: nar/1abc.nar.xz\n\
Compression: xz\n\
FileHash: sha256:0000\n\
FileSize: 100\n\
NarHash: sha256:1b2c3d\n\
NarSize: 4096\n\
References: \n\
Sig: k:AAAA==\n";

    #[test]
    fn security_sec56_correlation_rejects_oversized_retained_fields() {
        let valid = std::str::from_utf8(NARINFO).unwrap();
        assert!(parse_correlation(NARINFO).is_some());
        let mut accepted = Vec::new();
        for size in [4096, 65536] {
            for field in ["1abc.nar.xz", "1b2c3d", "aaaa-x"] {
                let body = valid.replace(field, &"a".repeat(size));
                assert!(body.len() < crate::source::MAX_NARINFO_BYTES);
                if parse_correlation(body.as_bytes()).is_some() {
                    accepted.push((field, size));
                }
            }
        }
        assert!(
            accepted.is_empty(),
            "retained oversized fields {accepted:?}"
        );
    }

    #[test]
    fn file_size_is_first_and_unambiguous() {
        assert_eq!(
            file_size(b"URL: nar/x.nar.xz\nFileSize: 42\nNarSize: 100\n"),
            Some(42)
        );
        assert_eq!(file_size(b"FileSize: 1\nFileSize: 2\n"), None);
        assert_eq!(file_size(b"FileSize: x\n"), None);
        assert_eq!(file_size(b"NarSize: 100\n"), None);
    }

    #[test]
    fn parses_the_three_correlation_fields_and_strips_nar_prefix() {
        let c = parse_correlation(NARINFO).unwrap();
        assert_eq!(c.token.as_str(), "1abc.nar.xz");
        assert_eq!(c.nar_hash.as_str(), "sha256:1b2c3d");
        assert_eq!(c.nar_size, 4096);
        // The UNSIGNED transport descriptor is captured authoritatively.
        assert_eq!(c.transport.compression, NarCompression::Compressed);
    }

    #[test]
    fn compression_is_authoritative_not_the_url_suffix() {
        // THE 6th-recurrence ANTI-TRAP at the parse layer: a spec-valid narinfo whose
        // URL ends `.nar` but whose Compression is `xz` is COMPRESSED - the suffix lies,
        // the Compression field is authoritative.
        let raw_suffix_xz = b"URL: nar/deadbeef.nar\nCompression: xz\nFileSize: 42\n\
NarHash: sha256:abc\nNarSize: 100\n";
        let c = parse_correlation(raw_suffix_xz).unwrap();
        assert_eq!(c.token.as_str(), "deadbeef.nar");
        assert_eq!(
            c.transport.compression,
            NarCompression::Compressed,
            "Compression: xz is COMPRESSED even though the URL ends .nar"
        );

        // Compression: none is Raw (the genuinely-uncompressed endpoint).
        let raw = b"URL: nar/deadbeef.nar\nCompression: none\nFileSize: 100\n\
NarHash: sha256:abc\nNarSize: 100\n";
        assert_eq!(
            parse_correlation(raw).unwrap().transport.compression,
            NarCompression::Raw
        );

        // Absent or DUPLICATED Compression degrades to Unknown (fail-safe NOT-raw),
        // without rejecting the signed-trio correlation.
        let absent = b"URL: nar/deadbeef.nar\nNarHash: sha256:abc\nNarSize: 100\n";
        assert_eq!(
            parse_correlation(absent).unwrap().transport.compression,
            NarCompression::Unknown
        );
        let dup = b"URL: nar/deadbeef.nar\nCompression: none\nCompression: xz\n\
NarHash: sha256:abc\nNarSize: 100\n";
        let c = parse_correlation(dup).unwrap();
        assert_eq!(
            c.transport.compression,
            NarCompression::Unknown,
            "a duplicated Compression is ambiguous -> Unknown, but correlation still stands"
        );
        assert_eq!(c.nar_size, 100);
    }

    #[test]
    fn missing_field_skips_recording() {
        let no_hash = b"URL: nar/1abc.nar.xz\nNarSize: 10\n";
        assert!(parse_correlation(no_hash).is_none());
    }

    #[test]
    fn duplicate_field_skips_recording() {
        // Correlation probe (TASK-102 fix cycle #2): a DUPLICATED single-line field is ambiguous,
        // so `parse_correlation` refuses it (returns None) - the SAME first-occurrence +
        // duplicate-reject rule `public_allowlist::field` enforces, so correlation and the
        // publication proof can never disagree about which value a field carries. Neuter the
        // `is_some() -> None` guard and a first-vs-last split re-opens.
        let dup_url = b"URL: nar/1abc.nar.xz\nURL: nar/evil.nar.xz\n\
NarHash: sha256:1b2c3d\nNarSize: 4096\n";
        assert!(
            parse_correlation(dup_url).is_none(),
            "a duplicate URL is ambiguous and must not correlate"
        );
        let dup_size = b"URL: nar/1abc.nar.xz\nNarHash: sha256:1b2c3d\n\
NarSize: 4096\nNarSize: 1\n";
        assert!(
            parse_correlation(dup_size).is_none(),
            "a duplicate NarSize is ambiguous and must not correlate"
        );
    }

    #[test]
    fn duplicate_store_path_is_ambiguous_and_yields_no_store_path() {
        // TASK-77: a DUPLICATED StorePath is ambiguous (which one did the signature cover?), so
        // announce-after-fetch must not pick one - it degrades to `None` (fail-safe: no store path,
        // no holder claim). Unlike the mandatory trio, a duplicate StorePath does NOT reject the
        // whole correlation: the signed trio still drives the normal SignedNarHash path.
        let dup_store_path = b"StorePath: /nix/store/aaaa-x\nStorePath: /nix/store/bbbb-y\n\
URL: nar/1abc.nar.xz\nNarHash: sha256:1b2c3d\nNarSize: 4096\n";
        let c = parse_correlation(dup_store_path).expect("the signed trio still correlates");
        assert_eq!(
            c.store_path, None,
            "an ambiguous (duplicated) StorePath must not be announced under"
        );
        assert_eq!(c.nar_hash.as_str(), "sha256:1b2c3d");
    }

    #[test]
    fn absent_store_path_yields_none_but_still_correlates() {
        // A narinfo with no StorePath still correlates (the trio is present); announce-after-fetch
        // simply does not fire for it.
        let no_store_path = b"URL: nar/1abc.nar.xz\nNarHash: sha256:1b2c3d\nNarSize: 4096\n";
        let c = parse_correlation(no_store_path).expect("the trio correlates");
        assert_eq!(c.store_path, None);
    }

    #[test]
    fn records_and_looks_up_by_token() {
        let catalog = NarCatalog::new();
        let c = parse_correlation(NARINFO).unwrap();
        let hash = c.nar_hash.clone();
        // TASK-77: the signed StorePath is captured for announce-after-fetch.
        assert_eq!(c.store_path.as_deref(), Some("/nix/store/aaaa-x"));
        catalog.record(c.token, c.nar_hash, c.nar_size, c.transport, c.store_path);

        let meta = catalog.meta_for_token("1abc.nar.xz").unwrap();
        assert_eq!(meta.nar_hash, hash);
        assert_eq!(meta.nar_size, 4096);
        assert_eq!(meta.transport.compression, NarCompression::Compressed);
        assert_eq!(meta.store_path.as_deref(), Some("/nix/store/aaaa-x"));
        // An unknown token is a miss, not a panic.
        assert!(catalog.meta_for_token("unknown.nar").is_none());
    }

    #[test]
    fn two_tokens_sharing_a_nar_hash_are_both_retained_distinctly() {
        // The one-to-many case that sank the reverse map: same uncompressed NAR
        // (same NarHash), different compression -> different tokens. Each token
        // must resolve to ITS OWN entry so the daemon fetches the right token.
        let catalog = NarCatalog::new();
        let hash = NarHash::new("sha256:sharedhash");
        catalog.record(
            NarPathToken::new("aaaa.nar.xz"),
            hash.clone(),
            4096,
            NarinfoTransport::default(),
            None,
        );
        catalog.record(
            NarPathToken::new("bbbb.nar.zst"),
            hash.clone(),
            4096,
            NarinfoTransport::default(),
            None,
        );

        // Both forward entries survive carrying the shared hash - neither
        // overwrote the other (a reverse NarHash->token map could not do this).
        assert_eq!(
            catalog.meta_for_token("aaaa.nar.xz").unwrap().nar_hash,
            hash
        );
        assert_eq!(
            catalog.meta_for_token("bbbb.nar.zst").unwrap().nar_hash,
            hash
        );
    }

    /// Test seam for the LRU tests: record token `i` carrying hash `i`.
    fn record_n(catalog: &NarCatalog, i: usize) {
        catalog.record(
            NarPathToken::new(format!("t{i:03}.nar.xz")),
            NarHash::new(format!("sha256:{i}")),
            1,
            NarinfoTransport::default(),
            None,
        );
    }

    #[test]
    fn eviction_caps_entry_count_drops_the_oldest_and_keeps_the_newest() {
        // TASK-373 bite: on the pre-cap (unbounded) catalog the len assert below
        // sees cap+1 entries and nothing is ever evicted (RED there, GREEN here).
        let cap = NonZeroUsize::new(8).unwrap();
        let catalog = NarCatalog::with_max_entries(cap);
        // cap+1 distinct tokens, each newer than the last.
        for i in 0..cap.get() + 1 {
            record_n(&catalog, i);
        }
        let len = catalog
            .inner
            .read()
            .expect("catalog lock poisoned")
            .by_token
            .len();
        assert_eq!(len, cap.get(), "the cap holds exactly in steady state");
        // The OLDEST token was the victim; the just-recorded NEWEST survived.
        assert!(
            catalog.meta_for_token("t000.nar.xz").is_none(),
            "the oldest entry must be evicted"
        );
        assert!(
            catalog
                .meta_for_token(&format!("t{:03}.nar.xz", cap.get()))
                .is_some(),
            "the just-recorded entry must survive its own eviction pass"
        );
    }

    #[test]
    fn a_re_requested_token_is_refreshed_and_survives_eviction() {
        // TASK-373: recency is refreshed on BOTH use paths - a lookup hit (the
        // GET /nar/<token> re-request) and a re-record (the narinfo served
        // again) - so the next over-cap eviction drops the untouched entry, not
        // the re-requested one.
        let cap = NonZeroUsize::new(4).unwrap();
        let catalog = NarCatalog::with_max_entries(cap);
        for i in 0..cap.get() {
            record_n(&catalog, i);
        }
        // Re-request t0 (a NAR-style lookup hit) and t1 (a re-served narinfo).
        assert!(catalog.meta_for_token("t000.nar.xz").is_some());
        record_n(&catalog, 1);
        // One more distinct token pushes over the cap; the victim must be t2
        // (the new least-recently-used), NOT the refreshed t0/t1.
        record_n(&catalog, cap.get());
        assert!(catalog.meta_for_token("t000.nar.xz").is_some());
        assert!(catalog.meta_for_token("t001.nar.xz").is_some());
        assert!(
            catalog.meta_for_token("t002.nar.xz").is_none(),
            "the untouched entry is the eviction victim"
        );
        assert!(catalog.meta_for_token("t003.nar.xz").is_some());
        assert!(catalog.meta_for_token("t004.nar.xz").is_some());
    }
}
