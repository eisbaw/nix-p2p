//! Persistent narinfo disk cache layered UNDER [`NarinfoSource`] (task-8).
//!
//! First real module layering: `NarinfoDiskCache` wraps any inner
//! [`NarinfoSource`] (wave-1: [`crate::upstream::UpstreamHttp`]) and turns it
//! into disk-cache-over-upstream. The serving layer is untouched - it still sees
//! one `NarinfoSource` - which is the whole point of the seam.
//!
//! Design commitments (TESTING.md + task-8 ACs):
//!   * BYTE-VERBATIM (AC#3). What is stored and served is the ORIGINAL upstream
//!     narinfo bytes, never a parsed-then-reserialised struct. The bytes live in
//!     a framed entry file (a small text header + the verbatim body, delimited by
//!     a blank line and length-checked), so odd field ordering, unknown fields,
//!     multiple `Sig:` lines, absent `Deriver`, empty `References` and CRLF all
//!     survive - on disk and across a restart. We MAY parse a read-only COPY to
//!     derive the correlation index (below); we never mutate what we serve.
//!   * NIX TTL SEMANTICS (AC#2). Positive entries (200) live [`POSITIVE_TTL`]
//!     (30 days, Nix default); negative entries (404) live [`NEGATIVE_TTL`]
//!     (3600 s, Nix default). Only 200 and 404 are cached - a 403/5xx/transport
//!     error is transient and passes straight through, exactly as Nix treats it.
//!     Time comes from an injected [`Clock`] so tests drive expiry deterministically.
//!   * VALIDATE-THEN-ATOMIC-RENAME (AC#4). An upstream narinfo is validated
//!     ([`is_well_formed_narinfo`]) BEFORE it is written; a truncated/short body
//!     fails validation and never enters the cache. The entry is written to a
//!     unique tmp file under `<root>/.tmp`, then atomically renamed into place, so
//!     a reader never sees a partial file. There is deliberately NO fsync (lan-share
//!     overhead goal, 2026-12-03): four fsyncs per miss, serialised under the
//!     bookkeeping lock, made every cold narinfo slower than fetching upstream
//!     directly. This is a cache, so after a crash a lost or torn entry is a miss:
//!     the frame's `body_len` guard rejects a truncated or zero-length file on READ,
//!     which is then discarded and refetched, never served; Nix still checks the
//!     narinfo signature itself. Fail-closed: an incomplete input resolves to
//!     refetch, never to a "valid" entry.
//!
//! Correlation persistence (task-4's deferred steady-state, implemented here):
//! `NarinfoDiskCache` also implements [`crate::catalog::CorrelationStore`]. A
//! warm Nix client skips the narinfo GET (30-day client cache) and, after a
//! daemon restart, sends only `GET /nar/<token>` - the in-memory
//! [`crate::catalog::NarCatalog`] is cold and has no correlation. The server then
//! consults THIS store, which derives `token -> (NarHash, NarSize)` by a
//! READ-ONLY parse of the cached narinfo bytes, so the daemon can still dispatch
//! [`crate::source::NarKey::SignedNarHash`] from persisted state. The correlation
//! is a DERIVED VIEW of the byte-verbatim cache (never a separately-persisted map
//! that could drift): a `token -> store_hash` index accelerates the lookup, but
//! the returned meta is always re-read and re-parsed from the actual entry file,
//! so it cannot diverge from the bytes. Forward-only (`token -> hash`), as a NAR
//! request needs - never the lossy reverse map task-4 rejected.
//!
//! Signed-upstream scope (wave-1 limit, be explicit): [`is_well_formed_narinfo`]
//! requires a `Sig:` line, so an UNSIGNED narinfo (a private/unsigned
//! substituter) is never cached - it is passed through but refetched on every
//! request. This is deliberate for wave 1, whose trust chain and only deployment
//! target are SIGNED caches (cache.nixos.org-style, `require-sigs` on per
//! TESTING.md): requiring `Sig` makes the truncation guard strong (a trailing
//! truncation typically severs the last-line `Sig`). Decoupling truncation
//! detection from signature presence - so unsigned upstreams cache too - is a
//! filed wave-2 follow-up, not an accident.
//!
//! Bounds + eviction (TASK-27). The on-disk cache is BEST-EFFORT bounded (in steady
//! state) by an integer `max_entries` COUNT — NOT a hard on-disk cap: crash-orphan
//! `.nic` files can drift the actual count above it (see "Cap honesty" below). It is
//! a constructor parameter; [`NarinfoDiskCache::new`] applies
//! [`DEFAULT_MAX_ENTRIES`], [`NarinfoDiskCache::with_max_entries`] takes an
//! explicit cap). Count (not bytes) because each entry is already per-entry
//! byte-capped at [`crate::source::MAX_NARINFO_BYTES`], so a count cap bounds disk
//! within a known factor while keeping the eviction ordering key an integer.
//! When an install pushes the live-entry count over the cap, the OLDEST entries
//! by `fetched_at` (an integer Unix-seconds stamp; ties broken by store-hash for
//! determinism) are evicted - an LRU-by-fetch-time policy. Eviction NEVER causes
//! a wrong serve: an evicted entry is simply a cache MISS that re-fetches upstream
//! (which Nix re-verifies sig+NarHash regardless), never a stale/wrong narinfo.
//!
//! Negative-entry invalidation (holdings gain): a 404 is a statement about the
//! UPSTREAM as of `fetched_at`, but the cache fronts the COMBINED LAN+upstream source
//! in the daemon - a LAN peer can admit a path seconds after a miss was cached, and
//! the 1 h negative would then hide it. So the daemon registers a holdings observer
//! (see [`NarinfoDiskCache::invalidate_negatives`]): when a LAN peer's pushed holdings
//! GAIN a store fingerprint, the matching negative entries are dropped - a dropped
//! negative is just a refetch, which then consults the LAN again, so over-dropping is
//! always safe and under-dropping never is. Positives are never touched: a cached
//! 200 is the truth regardless of holdings.
//!
//! Restart warm-up (TASK-27 AC#2). Steady-state startup reads a single sidecar
//! index file (`<root>/index`), an append-only log of install records
//! (`+ \t store_hash \t fetched_at \t token \t status`) and removal records
//! (`- \t store_hash`), and replays it into the in-memory bookkeeping from that ONE
//! file read - it does NOT open, frame-decode and re-validate every `.nic` as the
//! old `rebuild_index` did. Each mutation appends O(1) lines; the log is rewritten
//! compactly (atomic tmp + rename) at startup and whenever it grows past twice the
//! live set, so its size stays O(live entries). A torn final line (a crash
//! mid-append) is ignored. It is a DERIVED CACHE, never authoritative: serving reads
//! `<hash>.nic` directly by hash (never via the index) and re-validates, and
//! correlation re-parses the actual `.nic`, so a stale/absent/corrupt sidecar can
//! never produce a wrong serve - at worst it costs an extra refetch. A cache dir
//! with entries but no sidecar (a legacy dir, or a torn write) is bootstrapped
//! ONCE by a full scan and then persisted, so the next restart is cheap again.
//!
//! Cap honesty (be explicit): the count cap holds exactly in steady state, but it
//! is reconciled against the actual `.nic` files ONLY when the sidecar is absent or
//! corrupt (the rescan path). A crash between the `.nic` rename and the sidecar
//! append - or a sidecar-write failure - can leave orphan `.nic` files that
//! `book` never counts and eviction never reaps, so across repeated crashes the
//! on-disk count can drift ABOVE `max_entries`. This never causes a wrong serve
//! (an orphan is a valid entry; a phantom is a miss); it only weakens the bound
//! until the next absent/corrupt-sidecar rescan. Tightening this would need a
//! periodic reconciliation (e.g. rescan when a cheap dir-entry count disagrees
//! with `book`), deliberately not added here.
//!
//! I/O note: reads and writes run on `spawn_blocking` threads. The MISS-path sidecar
//! append (one small write, no fsync) runs after the bookkeeping lock is released,
//! under a separate log lock taken before that release so the log order is the
//! memory order. The occasional compaction is O(live entries), amortised over at
//! least as many installs.

use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use http_body_util::BodyExt;
use rustix::fs::{AtFlags, CWD, Dir, Mode, OFlags, open, openat, renameat, unlinkat};

use crate::catalog::{CorrelationStore, NarMeta};
use crate::source::{
    NarCompression, NarHash, NarinfoSource, NarinfoTransport, SourceError, StoreHash,
    UpstreamResponse,
};

#[cfg(test)]
use crate::nixbase32::ALPHABET as NIX_BASE32;
use crate::nixbase32::{STORE_HASH_LEN, is_valid_store_hash_bytes};

/// Positive narinfo TTL: 30 days, matching Nix's default `narinfo-cache-positive-ttl`.
pub const POSITIVE_TTL: Duration = Duration::from_secs(30 * 24 * 3600);
/// Negative narinfo TTL: 3600 s, matching Nix's default `narinfo-cache-negative-ttl`.
pub const NEGATIVE_TTL: Duration = Duration::from_secs(3600);

/// Default on-disk entry cap when the caller does not pass one to
/// [`NarinfoDiskCache::new`]. Chosen so the cache is BEST-EFFORT bounded by default —
/// steady-state eviction holds the live-entry count at/under this, though it is NOT a
/// hard on-disk cap (crash-orphan `.nic` files can drift the actual count above it
/// until the next rescan; see the module "Cap honesty" note) — while being ample for a
/// workstation substituter: at the per-entry [`crate::source::MAX_NARINFO_BYTES`]
/// ceiling this is a loose upper bound, and real narinfos are ~1 KiB, so the
/// steady-state footprint is far smaller. An operator who wants a different cap uses
/// [`NarinfoDiskCache::with_max_entries`].
pub const DEFAULT_MAX_ENTRIES: usize = 100_000;

/// Filename of the compact sidecar index under `<root>`. Not a `.nic` file, so the
/// entry scan skips it and [`safe_key`] would reject it as a store hash anyway.
const INDEX_FILE: &str = "index";

/// Magic first line of the sidecar index; a version bump invalidates an old
/// sidecar (it fails to parse -> a one-time full rescan rebuilds and rewrites it).
/// v3 added the per-install `status` column (negative invalidation); v4 adds the
/// `raw_token` column (`<narhash-digest>.nar`) so a raw-rewritten URL handed out
/// before a restart correlates straight from the sidecar without rescanning `.nic`s.
const INDEX_MAGIC: &str = "NIXP2P-NARINFO-INDEX\t4";

/// Records the sidecar log may carry beyond twice the live set before it is
/// compacted, so a small cache does not rewrite its log every few installs.
const INDEX_COMPACT_SLACK: usize = 64;

/// Upper bound on ONE sidecar record's bytes: the op, separators, the 32-char
/// store hash, a Unix-seconds stamp, a 3-char status and both URL tokens.
const MAX_INDEX_RECORD_BYTES: usize = 512;
const _: () = assert!(
    1 + 5
        + STORE_HASH_LEN
        + 20
        + 3
        + 1
        + crate::catalog::MAX_TOKEN_BYTES
        + crate::catalog::MAX_NAR_HASH_BYTES
        + ".nar".len()
        <= MAX_INDEX_RECORD_BYTES
);

/// Upper bound on one entry FILE's bytes: the verbatim narinfo body (bounded at
/// [`crate::source::MAX_NARINFO_BYTES`] on every network write path) plus the
/// frame's fixed text header. A larger `.nic` is corrupt or hostile by
/// construction - no path this cache offers can produce one - so the read treats
/// it as invalid rather than reading it whole.
const MAX_ENTRY_FILE_BYTES: usize = crate::source::MAX_NARINFO_BYTES + 512;

/// Injected time source, so TTL expiry is deterministic under test.
///
/// A trait (not a hardcoded `SystemTime::now()`) because AC#2 requires driving a
/// 404 across its 3600 s TTL and a 200 across its 30-day TTL without sleeping.
pub trait Clock: Send + Sync {
    /// Seconds since the Unix epoch.
    fn now_unix_secs(&self) -> u64;
}

/// Wall-clock time for production.
#[derive(Debug, Default, Clone)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix_secs(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            // A clock before the epoch is absurd; treat as time zero rather than
            // panicking on the request path.
            .unwrap_or(0)
    }
}

/// Where the narinfo disk cache ended up once the daemon reconciled its two CLI
/// flags (`--narinfo-cache-dir`, `--no-narinfo-cache`) with the environment
/// (TASK-29 AC#1). The four outcomes are kept DISTINCT — rather than collapsing
/// to `Option<PathBuf>` — so the daemon can log precisely WHY it is (or is not)
/// caching, and so the failure policy can differ: a DEFAULT dir that will not open
/// is a warning (the operator did not ask for it), whereas an EXPLICIT dir that
/// will not open is fatal (they did).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NarinfoCacheChoice {
    /// The operator opted out with `--no-narinfo-cache`. Run pure-upstream.
    Disabled,
    /// The operator named a directory with `--narinfo-cache-dir DIR`. A failure to
    /// open THIS path must be fatal — they asked for it explicitly.
    Explicit(PathBuf),
    /// No flag was given, so the cache defaults ON at the XDG state path (AC#1).
    /// A failure to open a DEFAULT path is a warning, not fatal: a convenience
    /// default must never brick a daemon that would otherwise serve fine.
    Default(PathBuf),
    /// No flag, and neither `HOME` nor `XDG_STATE_HOME` is set, so there is nowhere
    /// sensible to root a default. Run pure-upstream with a warning rather than
    /// guess an absolute path.
    NoDefault,
}

/// Resolve the EFFECTIVE narinfo cache directory from the two CLI flags and an
/// injected environment lookup (TASK-29 AC#1). Pure and env-injected so the
/// precedence is unit-tested without touching real process env vars or disk; the
/// daemon passes `|k| std::env::var(k).ok()`.
///
/// Precedence, highest first:
///   1. `disabled` (`--no-narinfo-cache`) → [`NarinfoCacheChoice::Disabled`]. The
///      caller rejects the contradictory `--narinfo-cache-dir` + `--no-narinfo-cache`
///      combination up front, so an opt-out here is unambiguous.
///   2. `explicit` (`--narinfo-cache-dir DIR`) → [`NarinfoCacheChoice::Explicit`],
///      honoured verbatim.
///   3. neither → the XDG default: `$XDG_STATE_HOME/nix-p2p/narinfo`, falling back
///      to `$HOME/.local/state/nix-p2p/narinfo` when `XDG_STATE_HOME` is unset,
///      empty, or (spec-invalid) relative. If neither yields an ABSOLUTE base,
///      [`NarinfoCacheChoice::NoDefault`].
///
/// XDG *state* (not *cache*) is deliberate: the entries back the persistent
/// `token → NarHash` correlation a warm daemon dispatches after an in-memory-cold
/// restart — state that should survive a reboot — even though it is re-derivable
/// and count-capped (TASK-27), which is exactly why a missing default is only
/// best-effort rather than fatal. NOTE (privacy scope): enabling this by default
/// means WHICH narinfos an operator fetched are now recorded on local disk. That is
/// a LOCAL cache (re-derivable, count-capped, off-worker per TASK-28), not a network
/// disclosure; the operator-contract task (TASK-120) will refine the state-dir/mode.
pub fn resolve_narinfo_cache_dir(
    explicit: Option<&str>,
    disabled: bool,
    getenv: impl Fn(&str) -> Option<String>,
) -> NarinfoCacheChoice {
    if disabled {
        return NarinfoCacheChoice::Disabled;
    }
    if let Some(dir) = explicit {
        return NarinfoCacheChoice::Explicit(PathBuf::from(dir));
    }
    // A usable base must be an ABSOLUTE path. XDG_STATE_HOME is required by the XDG
    // spec to be absolute; a relative or empty value is ignored in favour of HOME.
    let absolute = |s: String| -> Option<PathBuf> {
        let p = PathBuf::from(s);
        p.is_absolute().then_some(p)
    };
    let base = getenv("XDG_STATE_HOME")
        .filter(|s| !s.is_empty())
        .and_then(absolute)
        .or_else(|| {
            getenv("HOME")
                .filter(|s| !s.is_empty())
                .and_then(absolute)
                .map(|home| home.join(".local").join("state"))
        });
    match base {
        Some(base) => NarinfoCacheChoice::Default(base.join("nix-p2p").join("narinfo")),
        None => NarinfoCacheChoice::NoDefault,
    }
}

/// The error string both daemon binaries emit when `--narinfo-cache-dir` and
/// `--no-narinfo-cache` are passed together. Shared here so the two parse-time
/// guards cannot drift their wording (SSOT).
pub const NARINFO_CACHE_FLAG_CONFLICT: &str =
    "--narinfo-cache-dir and --no-narinfo-cache are contradictory; pass at most one";

/// The result of turning a resolved [`NarinfoCacheChoice`] into a live narinfo
/// layer. Built once in [`build_narinfo_layer`] and shared by BOTH daemon binaries,
/// so the fatal-explicit / soft-fail-default policy and the (source, correlation)
/// wiring live in ONE place rather than being copy-pasted and left to drift. The
/// caller owns only the LOGGING and the process-exit decision — everything that
/// decides WHICH source to serve is here.
pub enum NarinfoLayer {
    /// The cache is active. `narinfo` is disk-cache-over-upstream, `correlation` the
    /// matching persistent store, `dir` the resolved directory (for the log line),
    /// and `cache` the CONCRETE cache - the binary wires its holdings-gain
    /// invalidation observer against it (a positive/negative trait object cannot
    /// carry crate-specific methods).
    Cached {
        narinfo: std::sync::Arc<dyn NarinfoSource>,
        correlation: std::sync::Arc<dyn CorrelationStore>,
        dir: PathBuf,
        cache: std::sync::Arc<NarinfoDiskCache>,
    },
    /// No cache: pure-upstream passthrough. `reason` records WHY so the caller logs
    /// the precise cause without re-deriving it.
    PassThrough {
        narinfo: std::sync::Arc<dyn NarinfoSource>,
        correlation: std::sync::Arc<dyn CorrelationStore>,
        reason: PassThroughReason,
    },
    /// An EXPLICIT `--narinfo-cache-dir` could not be opened. The operator asked for
    /// it, so this is FATAL: the caller logs the error and aborts (fail-fast).
    ExplicitOpenFailed { dir: PathBuf, err: std::io::Error },
}

/// Why a [`NarinfoLayer::PassThrough`] carries no cache — kept distinct so the
/// caller emits the right (and only the right) log line.
pub enum PassThroughReason {
    /// `--no-narinfo-cache`: the operator opted out.
    Disabled,
    /// No flag and no `HOME`/`XDG_STATE_HOME` to root a default.
    NoDefault,
    /// A DEFAULT dir that would not open. Best-effort: the caller WARNS (naming the
    /// `dir` and `err`) and serves pure-upstream rather than bricking a daemon that
    /// would otherwise serve fine.
    DefaultOpenFailed { dir: PathBuf, err: std::io::Error },
}

/// Turn a resolved [`NarinfoCacheChoice`] into a [`NarinfoLayer`], applying the ONE
/// failure policy both binaries share: a DEFAULT dir that will not open soft-fails
/// to pure-upstream, an EXPLICIT one is fatal. Pure w.r.t. the environment (the
/// choice is resolved by [`resolve_narinfo_cache_dir`] beforehand); it does touch
/// the filesystem via [`NarinfoDiskCache::new`], exactly as the daemon start-up must.
pub fn build_narinfo_layer(
    choice: NarinfoCacheChoice,
    upstream: std::sync::Arc<dyn NarinfoSource>,
    clock: std::sync::Arc<dyn Clock>,
) -> NarinfoLayer {
    let pass_through = |reason| NarinfoLayer::PassThrough {
        narinfo: upstream.clone(),
        correlation: std::sync::Arc::new(crate::catalog::NullCorrelation),
        reason,
    };
    let (dir, is_default) = match choice {
        NarinfoCacheChoice::Disabled => return pass_through(PassThroughReason::Disabled),
        NarinfoCacheChoice::NoDefault => return pass_through(PassThroughReason::NoDefault),
        NarinfoCacheChoice::Explicit(dir) => (dir, false),
        NarinfoCacheChoice::Default(dir) => (dir, true),
    };
    match NarinfoDiskCache::new(&dir, upstream.clone(), clock) {
        Ok(cache) => {
            let cache = std::sync::Arc::new(cache);
            NarinfoLayer::Cached {
                narinfo: cache.clone(),
                correlation: cache.clone(),
                dir,
                cache,
            }
        }
        Err(err) if is_default => pass_through(PassThroughReason::DefaultOpenFailed { dir, err }),
        Err(err) => NarinfoLayer::ExplicitOpenFailed { dir, err },
    }
}

/// What kind of cached outcome an entry records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    /// A 200 with a verbatim narinfo body.
    Positive,
    /// A 404 (path absent upstream) - no body.
    Negative,
}

/// Response header marking a 404 the DELEGATION produced (no LAN peer holds or is
/// admitting the path; the daemon did not ask the upstream). Unlike an upstream 404 it is
/// a statement about the LAN's CURRENT holdings, not about the upstream - so it is never
/// negative-cached (this cache is an upstream cache), and a peer that gains the path is
/// picked up on the next request. Set by daemon-libp2p's proven-absent delegation.
pub const DELEGATED_404: &str = "x-nix-p2p-delegated";

/// A parsed cache entry: the framed header fields plus the verbatim body.
#[derive(Clone)]
struct Entry {
    kind: EntryKind,
    fetched_at: u64,
    /// Verbatim narinfo bytes (empty for a negative entry).
    body: Vec<u8>,
}

/// Magic line identifying our framed entry format; a version bump invalidates
/// old entries (they fail to parse -> treated as a miss -> refetched).
/// The version deliberately STAYS at `1`: the one defect a bump could purge
/// (entries installed before the framing write-time gates) is already
/// revalidated ON READ - `Entry::decode` re-runs `is_well_formed_narinfo`, and
/// only the BODY is ever stored, never the upstream response headers, so a
/// cached entry cannot smuggle framing or a poisoned header set either way.
const ENTRY_MAGIC: &str = "NIXP2P-NARINFO-CACHE\t1";

impl Entry {
    /// Serialise to the on-disk frame: a text header, a blank line, then the
    /// verbatim body. `body_len` lets the reader length-check for truncation.
    fn encode(&self) -> Vec<u8> {
        let status = match self.kind {
            EntryKind::Positive => 200u16,
            EntryKind::Negative => 404u16,
        };
        let header = format!(
            "{ENTRY_MAGIC}\nfetched_at\t{}\nstatus\t{}\nbody_len\t{}\n\n",
            self.fetched_at,
            status,
            self.body.len()
        );
        let mut out = header.into_bytes();
        out.extend_from_slice(&self.body);
        out
    }

    /// Parse a frame, returning `None` for ANY corruption (bad magic, malformed
    /// header, or a body whose length disagrees with `body_len` - the on-disk
    /// truncation signal). A `None` here means "discard and refetch", never serve.
    fn decode(raw: &[u8]) -> Option<Entry> {
        // Header ends at the first blank line; the body follows verbatim.
        let sep = find_subslice(raw, b"\n\n")?;
        let header = std::str::from_utf8(&raw[..sep]).ok()?;
        let body = &raw[sep + 2..];

        let mut fetched_at = None;
        let mut status = None;
        let mut body_len = None;
        let mut lines = header.lines();
        if lines.next()? != ENTRY_MAGIC {
            return None;
        }
        for line in lines {
            let (key, value) = line.split_once('\t')?;
            match key {
                "fetched_at" => fetched_at = value.parse::<u64>().ok(),
                "status" => status = value.parse::<u16>().ok(),
                "body_len" => body_len = value.parse::<usize>().ok(),
                _ => {}
            }
        }
        let fetched_at = fetched_at?;
        let status = status?;
        let body_len = body_len?;
        // Truncation guard: the stored body must be EXACTLY the promised length.
        if body.len() != body_len {
            return None;
        }
        let kind = match status {
            200 => EntryKind::Positive,
            404 => EntryKind::Negative,
            _ => return None,
        };
        // A positive entry must still hold a well-formed narinfo, or it is a
        // corrupt entry to discard (AC#4 read side).
        if kind == EntryKind::Positive && !is_well_formed_narinfo(body) {
            return None;
        }
        Some(Entry {
            kind,
            fetched_at,
            body: body.to_vec(),
        })
    }
}

#[cfg(feature = "fuzzing")]
pub(crate) fn decode_and_roundtrip_entry(raw: &[u8]) -> Option<bool> {
    let entry = Entry::decode(raw)?;
    let wire = entry.encode();
    let decoded = Entry::decode(&wire)?;
    Some(
        decoded.kind == entry.kind
            && decoded.fetched_at == entry.fetched_at
            && decoded.body == entry.body,
    )
}

/// One tracked entry's eviction/correlation metadata. The bytes live in the
/// `.nic` file; this is only what eviction and correlation need in memory.
struct Record {
    /// Integer Unix-seconds stamp the entry was fetched at - the LRU key.
    fetched_at: u64,
    /// The narinfo's verbatim upstream NAR token, for positive entries whose body
    /// parsed a correlation; `None` for negatives and un-parseable positives.
    token: Option<String>,
    /// The synthetic raw-rewritten URL token (`<narhash-digest>.nar`) when distinct
    /// from `token`, so a raw URL handed out before a restart correlates back here.
    raw_token: Option<String>,
    /// Which kind of outcome this entry records - needed to enumerate the
    /// negatives for the holdings-gain invalidation without decoding `.nic` files.
    kind: EntryKind,
}

/// In-memory bookkeeping for the on-disk cache: the single source of truth for
/// what is live, the LRU order, and the `token -> store_hash` correlation. All
/// views move together under one lock so they cannot race apart. Every field is a
/// DERIVED VIEW of the `.nic` files on disk (re-derivable by a full scan); it is
/// held in memory, and mirrored to the sidecar index, purely to make restart and
/// eviction cheap.
#[derive(Default)]
struct Bookkeeping {
    /// `store_hash -> Record` for every live entry.
    records: HashMap<String, Record>,
    /// `(fetched_at, store_hash)` ordered for O(log n) oldest-first eviction.
    lru: BTreeSet<(u64, String)>,
    /// Verbatim upstream `token -> store_hash` correlation (positive entries only).
    token_index: HashMap<String, String>,
    /// Synthetic raw `<narhash-digest>.nar -> store_hash` correlation when distinct
    /// from the upstream token (positive entries only).
    raw_token_index: HashMap<String, String>,
}

impl Bookkeeping {
    /// Drop `store_hash` from all views. A no-op if absent. The token maps are
    /// only cleared when they still point at THIS hash, so replacing an entry never
    /// unlinks a token that a newer entry has taken over.
    fn remove(&mut self, store_hash: &str) {
        if let Some(rec) = self.records.remove(store_hash) {
            self.lru.remove(&(rec.fetched_at, store_hash.to_string()));
            if let Some(token) = rec.token
                && self
                    .token_index
                    .get(&token)
                    .is_some_and(|h| h == store_hash)
            {
                self.token_index.remove(&token);
            }
            if let Some(raw_token) = rec.raw_token
                && self
                    .raw_token_index
                    .get(&raw_token)
                    .is_some_and(|h| h == store_hash)
            {
                self.raw_token_index.remove(&raw_token);
            }
        }
    }

    /// Insert (or replace) `store_hash`'s record across all views. Callers
    /// [`Bookkeeping::remove`] first when replacing so no stale LRU/token lingers.
    fn insert(
        &mut self,
        store_hash: &str,
        fetched_at: u64,
        token: Option<String>,
        raw_token: Option<String>,
        kind: EntryKind,
    ) {
        self.lru.insert((fetched_at, store_hash.to_string()));
        if let Some(token) = &token {
            self.token_index
                .insert(token.clone(), store_hash.to_string());
        }
        if let Some(raw_token) = &raw_token {
            self.raw_token_index
                .insert(raw_token.clone(), store_hash.to_string());
        }
        self.records.insert(
            store_hash.to_string(),
            Record {
                fetched_at,
                token,
                raw_token,
                kind,
            },
        );
    }

    /// The store hashes of every live NEGATIVE entry, for the holdings-gain
    /// invalidation. In-memory bookkeeping, so this is a cheap snapshot - no
    /// `.nic` decode is needed to know which entries are negatives (the sidecar
    /// carries the kind since index v3).
    fn negative_store_hashes(&self) -> Vec<String> {
        self.records
            .iter()
            .filter(|(_, record)| record.kind == EntryKind::Negative)
            .map(|(hash, _)| hash.clone())
            .collect()
    }
}

/// The open sidecar log and how many records it holds. `file` is `None` once a
/// write failed: appends stop and the next start rescans the `.nic` files.
#[derive(Default)]
struct IndexLog {
    file: Option<std::fs::File>,
    records: usize,
}

/// Disk + bookkeeping state, split out of [`NarinfoDiskCache`] so the blocking
/// `std::fs` work - ESPECIALLY the install/sidecar path - can
/// be handed to [`tokio::task::spawn_blocking`] and never runs on a Tokio worker
/// thread (TASK-28). Every method on `Shared` is synchronous blocking I/O; the
/// async [`NarinfoSource`]/[`CorrelationStore`] layer on [`NarinfoDiskCache`] owns
/// the `.await`. Held behind an `Arc` so a blocking closure can capture it
/// `'static` and outlive the poll that dispatched it.
struct Shared {
    root: PathBuf,
    /// Pin the verified staging directory through cleanup, writes and renames.
    staging: std::fs::File,
    clock: std::sync::Arc<dyn Clock>,
    positive_ttl: Duration,
    negative_ttl: Duration,
    /// Integer COUNT cap on live on-disk entries (AC#1). A constructor parameter,
    /// never a float; eviction keeps the live count at or below this.
    max_entries: NonZeroUsize,
    /// Monotonic counter for unique tmp names (a request never collides with a
    /// concurrent one mid-write).
    tmp_seq: AtomicU64,
    /// The single in-memory source of truth for liveness, LRU order and
    /// correlation. A derived view of the `.nic` files, mirrored to the sidecar.
    book: RwLock<Bookkeeping>,
    /// The sidecar log. Lock order: `book` before `index_log`, never the reverse.
    index_log: Mutex<IndexLog>,
    /// One slot per queued or running install. A replacement shares its worker.
    /// Invalidation clears the answer but retains the slot until the worker exits.
    pending: Mutex<HashMap<String, Option<std::sync::Arc<Entry>>>>,
    /// Serialize publication (rename through eviction) with invalidation.
    /// Temporary files are written concurrently. Never hold pending over I/O.
    publication: Mutex<()>,
    /// One identity per in-flight miss. A gain removes the identity
    /// so even a response decided before a gain but delivered later is fenced.
    misses: Mutex<HashMap<u64, String>>,
    next_miss: AtomicU64,
    /// Bytes written to the sidecar, for the per-install cost oracle.
    #[cfg(test)]
    index_bytes_written: AtomicU64,
}

/// Retain no miss history after completion or cancellation.
struct Miss<'a> {
    shared: &'a Shared,
    id: u64,
}

impl<'a> Miss<'a> {
    fn start(shared: &'a Shared, key: &str) -> Self {
        let id = shared.next_miss.fetch_add(1, Ordering::Relaxed);
        shared
            .misses
            .lock()
            .expect("misses poisoned")
            .insert(id, key.to_owned());
        Self { shared, id }
    }

    fn if_current(&self, install: impl FnOnce()) {
        // Keep this lock through insertion into pending (no disk I/O).
        // A gain before this point fences the miss, a later gain sees
        // either the pending write or the committed entry.
        let misses = self.shared.misses.lock().expect("misses poisoned");
        if misses.contains_key(&self.id) {
            install();
        }
    }
}

impl Drop for Miss<'_> {
    fn drop(&mut self) {
        self.shared
            .misses
            .lock()
            .expect("misses poisoned")
            .remove(&self.id);
    }
}

/// Persistent narinfo cache over an inner source. The async facade: it fronts the
/// blocking [`Shared`] disk state, dispatching every disk touch (read+validate,
/// the install, the correlation re-parse) onto
/// [`tokio::task::spawn_blocking`] so disk I/O never stalls a Tokio
/// worker (TASK-28). The `inner` async source stays here (it is `.await`ed, not
/// blocking), so only the pure-disk state moves behind the `Arc`.
pub struct NarinfoDiskCache {
    shared: std::sync::Arc<Shared>,
    inner: std::sync::Arc<dyn NarinfoSource>,
    read_slots: std::sync::Arc<tokio::sync::Semaphore>,
}

impl NarinfoDiskCache {
    // Bound the combined queue of cache hits and persisted correlations.
    // A cancelled Tokio blocking job can stay queued until a worker is free.
    const MAX_DISK_READS: usize = 64;

    async fn disk_read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Shared) -> T + Send + 'static,
    ) -> T {
        let permit = self
            .read_slots
            .clone()
            .acquire_owned()
            .await
            .expect("cache read semaphore never closes");
        let shared = self.shared.clone();
        // Dropping the set aborts a queued read. A running read cannot be
        // interrupted, so keep its permit until the worker drops the closure.
        // Background installs deliberately outlive requests and bypass this.
        let mut job = tokio::task::JoinSet::new();
        job.spawn_blocking(move || {
            let _permit = permit;
            read(&shared)
        });
        job.join_next()
            .await
            .expect("one cache read queued")
            .expect("cache read task panicked")
    }

    const MAX_DISK_INSTALLS: usize = 8;

    /// Wait until every admitted install has finished (tests and orderly shutdown).
    pub async fn settled(&self) {
        while !self
            .shared
            .pending
            .lock()
            .expect("narinfo pending poisoned")
            .is_empty()
        {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    }

    /// Never queue unbounded work on the blocking pool. At capacity, a new key
    /// bypasses persistence (the response still goes to Nix). For an existing
    /// key always replace the answer so a stale queued 404 cannot win.
    fn install_in_background(&self, store_hash: &StoreHash, entry: Entry) {
        let key = store_hash.as_str();
        let mut pending = self
            .shared
            .pending
            .lock()
            .expect("narinfo pending poisoned");
        if let Some(slot) = pending.get_mut(key) {
            *slot = Some(std::sync::Arc::new(entry));
            return;
        }
        if pending.len() >= Self::MAX_DISK_INSTALLS {
            return;
        }
        let key = key.to_owned();
        let mut entry = std::sync::Arc::new(entry);
        pending.insert(key.clone(), Some(entry.clone()));
        drop(pending);
        let shared = std::sync::Arc::clone(&self.shared);
        let correlation_only = self.requires_fresh_authority();
        tokio::task::spawn_blocking(move || {
            let started = std::time::Instant::now();
            loop {
                // Only a freshly authorized reply reaches this worker. In
                // correlation-only mode timestamps never authorize a hit,
                // so identical indexed bytes don't need a new TTL or rename.
                if !correlation_only || !shared.same_correlation(&key, &entry) {
                    shared.install_if_current(&key, &entry, true);
                }
                let mut pending = shared.pending.lock().expect("narinfo pending poisoned");
                // Pick up only the newest replacement. Decide whether to retire
                // under the same lock as admission, without holding it over I/O.
                match pending.get(&key) {
                    Some(Some(next)) if !std::sync::Arc::ptr_eq(next, &entry) => {
                        entry = next.clone();
                    }
                    _ => {
                        pending.remove(&key);
                        break;
                    }
                }
            }
            tracing::debug!(
                target: "request_timing",
                install_ms = started.elapsed().as_millis() as u64,
                "NARINFO-CACHE-INSTALL"
            );
        });
    }

    /// Invalidate the NEGATIVE entries whose store hash `now_held` accepts: a LAN
    /// peer just admitted the path (a holdings gain the caller names - the
    /// fingerprint mapping stays with the caller, keeping this cache free of any
    /// p2p knowledge), so the cached upstream-derived 404 must stop hiding it for
    /// the rest of [`NEGATIVE_TTL`]. Returns how many negatives were dropped.
    ///
    /// Blocking disk (unlinks + a sidecar append), but NOT the per-request fetch
    /// path TASK-28 keeps off the worker: it runs once per accepted holdings push
    /// that gains store paths, over the few live negatives. A dropped negative is
    /// only a refetch, so dropping too much is always safe.
    pub fn invalidate_negatives(&self, now_held: impl Fn(&str) -> bool) -> usize {
        self.shared.drop_negatives(&now_held)
    }

    /// Invalidate EVERY negative entry: a holdings gain whose additions cannot be
    /// enumerated (a Bloom full set). Returns how many were dropped.
    pub fn invalidate_all_negatives(&self) -> usize {
        self.shared.drop_negatives(&|_| true)
    }

    /// Build a cache rooted at `root`, fronting `inner`, timed by `clock`, bounded
    /// by [`DEFAULT_MAX_ENTRIES`]. See [`NarinfoDiskCache::with_max_entries`] to
    /// choose the cap.
    pub fn new(
        root: impl Into<PathBuf>,
        inner: std::sync::Arc<dyn NarinfoSource>,
        clock: std::sync::Arc<dyn Clock>,
    ) -> std::io::Result<Self> {
        let max_entries =
            NonZeroUsize::new(DEFAULT_MAX_ENTRIES).expect("DEFAULT_MAX_ENTRIES is nonzero");
        Self::with_max_entries(root, inner, clock, max_entries)
    }

    /// Build a cache with an explicit integer entry cap (AC#1). Loads the compact
    /// sidecar index once to warm bookkeeping from a previous process (the cheap
    /// restart path); if the sidecar is absent or unreadable it falls back to a
    /// one-time full scan and then writes the sidecar. Fails fast if `root` cannot
    /// be created.
    ///
    /// This runs at WIRING time (once, at daemon start), NOT on the async fetch
    /// path, so its blocking directory setup + one-shot index warm-up are kept
    /// synchronous on purpose: TASK-28 moves the PER-REQUEST disk work off-worker
    /// (read/install/correlation), not this one-time construction cost.
    pub fn with_max_entries(
        root: impl Into<PathBuf>,
        inner: std::sync::Arc<dyn NarinfoSource>,
        clock: std::sync::Arc<dyn Clock>,
        max_entries: NonZeroUsize,
    ) -> std::io::Result<Self> {
        let root = root.into();
        // DynamicUser + StateDirectory uses a systemd-managed symlink in the
        // configured root. Allow it, but never follow a staging child symlink.
        std::fs::create_dir_all(&root)?;
        let tmp_dir = root.join(".tmp");
        match std::fs::create_dir(&tmp_dir) {
            Err(err) if err.kind() != std::io::ErrorKind::AlreadyExists => return Err(err),
            _ => {}
        }
        let staging = std::fs::File::from(open(
            &tmp_dir,
            OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        // Reap crash leftovers relative to the same descriptor we opened.
        for entry in Dir::read_from(&staging)? {
            let entry = entry?;
            let name = entry.file_name();
            if !matches!(name.to_bytes(), b"." | b"..") {
                let _ = unlinkat(&staging, name, AtFlags::empty());
            }
        }
        let shared = std::sync::Arc::new(Shared {
            root,
            staging,
            clock,
            positive_ttl: POSITIVE_TTL,
            negative_ttl: NEGATIVE_TTL,
            max_entries,
            tmp_seq: AtomicU64::new(0),
            book: RwLock::new(Bookkeeping::default()),
            index_log: Mutex::new(IndexLog::default()),
            pending: Mutex::new(std::collections::HashMap::new()),
            publication: Mutex::new(()),
            misses: Mutex::new(HashMap::new()),
            next_miss: AtomicU64::new(0),
            #[cfg(test)]
            index_bytes_written: AtomicU64::new(0),
        });
        shared.load_index();
        Ok(NarinfoDiskCache {
            shared,
            inner,
            read_slots: std::sync::Arc::new(tokio::sync::Semaphore::new(Self::MAX_DISK_READS)),
        })
    }
}

impl Shared {
    /// Exclusively create a fresh staging file, leaving any colliding leaf
    /// untouched. The sidecar keeps its append handle after publication.
    fn stage(&self, stem: &str, bytes: &[u8]) -> std::io::Result<(String, std::fs::File)> {
        let seq = self.tmp_seq.fetch_add(1, Ordering::Relaxed);
        let name = format!("{stem}.{}.{seq}.tmp", std::process::id());
        let mut file = std::fs::File::from(openat(
            &self.staging,
            name.as_str(),
            OFlags::WRONLY
                | OFlags::APPEND
                | OFlags::CREATE
                | OFlags::EXCL
                | OFlags::NOFOLLOW
                | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        if let Err(err) = file.write_all(bytes) {
            let _ = unlinkat(&self.staging, name.as_str(), AtFlags::empty());
            return Err(err);
        }
        Ok((name, file))
    }

    fn publish(&self, name: &str, destination: &Path) -> std::io::Result<()> {
        if let Err(err) = renameat(&self.staging, name, CWD, destination) {
            let _ = unlinkat(&self.staging, name, AtFlags::empty());
            return Err(err.into());
        }
        Ok(())
    }

    /// Path of the sidecar index file.
    fn index_path(&self) -> PathBuf {
        self.root.join(INDEX_FILE)
    }

    /// Warm bookkeeping at startup. Prefer the sidecar log (ONE file read +
    /// replay, no per-entry `.nic` decode); if it is missing or corrupt, rebuild
    /// from a full scan. Either way the log is then rewritten compactly, which
    /// drops superseded records and a torn tail and opens the append handle.
    /// This is the AC#2 restart path.
    fn load_index(&self) {
        match self.read_sidecar() {
            Some(book) if book.records.len() <= self.max_entries.get() => {
                *self.book.write().expect("book poisoned") = book;
            }
            // A torn log can end between an install and its eviction records.
            // Never delete files based on that prefix. Reconcile actual entries
            // before trimming, including when the configured cap decreased.
            _ => self.rebuild_from_scan(),
        }
        // Honour the current cap even if a previous run used a larger one or a
        // legacy dir was over-cap.
        self.trim_to_cap();
        self.compact_index(true);
    }

    /// Read + replay the sidecar log. Returns `None` (fall back to a full scan)
    /// for ANY problem: absent file, bad magic, a malformed line, or a file OVER
    /// the record-count bound (which no write path can produce). A `None` here
    /// is never a wrong serve - it only forces the one-time rescan path.
    fn read_sidecar(&self) -> Option<Bookkeeping> {
        let raw = match read_bounded(&self.index_path(), self.index_byte_bound()) {
            Ok(Some(raw)) => raw,
            _ => return None,
        };
        replay_index(&raw)
    }

    /// The sidecar's byte bound: two records per live entry plus the compaction
    /// slack, each at most [`MAX_INDEX_RECORD_BYTES`], plus the magic line. The
    /// bound is derived from the RECORD format, not the narinfo bound: a sidecar
    /// holds one short record per entry, not a narinfo, so the narinfo bound
    /// would falsely "corrupt" a legitimately large index and force a rescan on
    /// every start.
    fn index_byte_bound(&self) -> usize {
        self.max_entries
            .get()
            .saturating_mul(2)
            .saturating_add(INDEX_COMPACT_SLACK)
            .saturating_mul(MAX_INDEX_RECORD_BYTES)
            .saturating_add(INDEX_MAGIC.len() + 1)
    }

    /// Serialise the current bookkeeping as a compact log: the magic line, then one
    /// install record per live entry, oldest-first (the LRU order), so the file is
    /// deterministic and greppable.
    fn serialize_sidecar(book: &Bookkeeping) -> Vec<u8> {
        let mut out = String::from(INDEX_MAGIC);
        out.push('\n');
        for (fetched_at, store_hash) in &book.lru {
            let record = book.records.get(store_hash);
            let token = record.and_then(|r| r.token.as_deref());
            let raw_token = record.and_then(|r| r.raw_token.as_deref());
            let status = record.map_or(404, |r| entry_status(r.kind));
            push_install_record(&mut out, store_hash, *fetched_at, token, raw_token, status);
        }
        out.into_bytes()
    }

    /// Rewrite the sidecar log from the current bookkeeping (tmp + rename, no fsync;
    /// see the module doc) and point later appends at the new file. Unless `force`,
    /// only when the log is open and [`index_is_bloated`].
    fn compact_index(&self, force: bool) {
        let book = self.book.read().expect("book poisoned");
        let mut log = self.index_log.lock().expect("index log poisoned");
        let bloated = log.file.is_some() && index_is_bloated(log.records, book.records.len());
        if !force && !bloated {
            return;
        }
        let bytes = Self::serialize_sidecar(&book);
        let records = book.records.len();
        // Still holding `index_log`: a mutation after this snapshot appends to the
        // new file, never to the one being replaced.
        drop(book);
        let written = self.stage("index", &bytes).and_then(|(name, file)| {
            self.publish(&name, &self.index_path())?;
            Ok(file)
        });
        match written {
            Ok(file) => {
                *log = IndexLog {
                    file: Some(file),
                    records,
                };
                #[cfg(test)]
                self.index_bytes_written
                    .fetch_add(bytes.len() as u64, Ordering::Relaxed);
            }
            Err(err) => {
                self.drop_index(&mut log, &err);
            }
        }
    }

    /// Append `lines`, holding `count` records, to the open sidecar log.
    fn append_index(&self, log: &mut IndexLog, lines: &str, count: usize) {
        let Some(file) = log.file.as_mut() else {
            return;
        };
        match file.write_all(lines.as_bytes()) {
            Ok(()) => {
                log.records += count;
                #[cfg(test)]
                self.index_bytes_written
                    .fetch_add(lines.len() as u64, Ordering::Relaxed);
            }
            Err(err) => self.drop_index(log, &err),
        }
    }

    /// A sidecar write failed: stop appending and remove the index, so the next
    /// start rescans the `.nic` files rather than trusting a log that missed
    /// records. Best-effort like every sidecar write - the sidecar is only an
    /// accelerator.
    fn drop_index(&self, log: &mut IndexLog, err: &std::io::Error) {
        let path = self.index_path();
        eprintln!("narinfo-cache: write sidecar: {err}; it is rebuilt at next start");
        log.file = None;
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => eprintln!("narinfo-cache: remove sidecar: {err}"),
        }
    }

    /// Path of the entry file for a store hash, or `None` if the hash is not a
    /// safe filename (a path-traversal or otherwise hostile key is never written
    /// or read - it simply bypasses the cache).
    fn entry_path(&self, store_hash: &str) -> Option<PathBuf> {
        let key = safe_key(store_hash)?;
        Some(self.root.join(format!("{key}.nic")))
    }

    /// Read and validate an entry from disk, honouring its TTL. Returns `None`
    /// (a miss) if absent, corrupt, or expired - and removes a corrupt/expired
    /// file so it is refetched cleanly. Never returns a stale or partial entry.
    fn read_fresh(&self, store_hash: &str) -> Option<Entry> {
        let path = self.entry_path(store_hash)?;
        let raw = match read_bounded(&path, MAX_ENTRY_FILE_BYTES) {
            Ok(Some(raw)) => raw,
            Ok(None) => {
                // Larger than any entry a write path can produce: corrupt or
                // hostile, so discard it like any corrupt entry (the next fetch
                // repopulates cleanly) - never read it whole.
                eprintln!(
                    "narinfo-cache: discarding oversized entry (> {} B); will refetch",
                    MAX_ENTRY_FILE_BYTES
                );
                let _ = std::fs::remove_file(&path);
                return None;
            }
            Err(err) => {
                // A missing file is a normal cache miss (silent). Any OTHER error
                // (permissions, I/O fault on an existing file) is a real problem
                // that would otherwise degrade silently into perpetual refetch -
                // surface it (fail-verbose; this is a path task-7's crash suite
                // exercises).
                if err.kind() != std::io::ErrorKind::NotFound {
                    eprintln!("narinfo-cache: read entry: {err}; will refetch");
                }
                return None;
            }
        };
        let Some(entry) = Entry::decode(&raw) else {
            // Corrupt entry: discard so the next fetch repopulates it cleanly.
            // Logged, not silent - a corrupt entry is a signal, not routine.
            eprintln!(
                "narinfo-cache: discarding corrupt entry ({} bytes); will refetch",
                raw.len()
            );
            let _ = std::fs::remove_file(&path);
            return None;
        };
        self.is_fresh(&entry).then_some(entry)
    }

    /// Whether `entry` is within its TTL (positive or negative) now.
    fn is_fresh(&self, entry: &Entry) -> bool {
        let ttl = match entry.kind {
            EntryKind::Positive => self.positive_ttl,
            EntryKind::Negative => self.negative_ttl,
        };
        let now = self.clock.now_unix_secs();
        // saturating_sub: a clock that went backwards must not underflow into a
        // huge "age" that wrongly expires everything.
        now.saturating_sub(entry.fetched_at) < ttl.as_secs()
    }

    /// Validate then atomically install an entry. The body is validated by the
    /// CALLER before this is reached; here we only guarantee the write is atomic
    /// (not durable; see the module doc). Best-effort: a write failure is logged and the fetch still
    /// serves the upstream bytes (caching is an optimisation, never a hard
    /// dependency of correctness).
    #[cfg(test)]
    fn install(&self, store_hash: &str, entry: &Entry) {
        self.install_if_current(store_hash, entry, false);
    }

    fn same_correlation(&self, key: &str, entry: &Entry) -> bool {
        if entry.kind != EntryKind::Positive
            || !self
                .book
                .read()
                .expect("book poisoned")
                .records
                .contains_key(key)
        {
            return false;
        }
        let Some(path) = self.entry_path(key) else {
            return false;
        };
        let Ok(Some(raw)) = read_bounded(&path, MAX_ENTRY_FILE_BYTES) else {
            return false;
        };
        let Some(old) = Entry::decode(&raw) else {
            return false;
        };
        if old.kind != EntryKind::Positive || old.body != entry.body {
            return false;
        }
        // An eviction or another alias may have displaced a token while
        // the file was read. Republish to repair missing correlations.
        let (token, raw_token) = entry_tokens(&entry.body);
        let book = self.book.read().expect("book poisoned");
        let owns = |owner: Option<&String>| owner.is_some_and(|hash| hash == key);
        book.records.get(key).is_some_and(|record| {
            record.kind == EntryKind::Positive
                && record.fetched_at == old.fetched_at
                && record.token == token
                && record.raw_token == raw_token
                && token.as_ref().is_none_or(|t| owns(book.token_index.get(t)))
                && raw_token
                    .as_ref()
                    .is_none_or(|t| owns(book.raw_token_index.get(t)))
        })
    }

    fn install_if_current(&self, store_hash: &str, entry: &Entry, queued: bool) {
        // Validate the key ONCE: a hostile hash never reaches the filesystem, and
        // the same validated key names both the tmp file and the final path (no
        // dead-defensive fallback).
        let Some(key) = safe_key(store_hash) else {
            return;
        };
        let final_path = self.root.join(format!("{key}.nic"));
        let (tmp, _) = match self.stage(&key, &entry.encode()) {
            Ok(staged) => staged,
            Err(err) => {
                eprintln!("narinfo-cache: write temporary entry: {err}");
                return;
            }
        };
        let _publication = self.publication.lock().expect("publication poisoned");
        // Removal invalidates a queued write. Reference identity distinguishes
        // even two different answers fetched during the same clock tick.
        if queued
            && !self
                .pending
                .lock()
                .expect("narinfo pending poisoned")
                .get(store_hash)
                .and_then(Option::as_ref)
                .is_some_and(|current| std::ptr::eq(current.as_ref(), entry))
        {
            let _ = unlinkat(&self.staging, tmp.as_str(), AtFlags::empty());
            return;
        }
        if let Err(err) = self.publish(&tmp, &final_path) {
            eprintln!("narinfo-cache: rename temporary entry: {err}");
            return;
        }
        // Record the freshly-installed entry, evict the oldest over-cap entries,
        // and log the change to the sidecar. Serving never consults this
        // bookkeeping, so an eviction can only turn a later request into a MISS
        // (refetch), never a wrong serve.
        let (token, raw_token) = if entry.kind == EntryKind::Positive {
            entry_tokens(&entry.body)
        } else {
            (None, None)
        };
        self.record_and_evict(store_hash, entry.fetched_at, token, raw_token, entry.kind);
    }

    /// Insert `store_hash` into bookkeeping, evict the oldest (coldest by
    /// `fetched_at`) entries while the live count exceeds `max_entries`, append the
    /// change to the sidecar log, then delete the evicted `.nic` files. The just-installed hash
    /// is never itself an eviction victim, so the cap is enforced by dropping COLD
    /// entries (AC#3). An evicted entry becomes a plain cache MISS on its next
    /// request and is re-fetched (never served stale).
    fn record_and_evict(
        &self,
        store_hash: &str,
        fetched_at: u64,
        token: Option<String>,
        raw_token: Option<String>,
        kind: EntryKind,
    ) {
        let mut lines = String::new();
        push_install_record(
            &mut lines,
            store_hash,
            fetched_at,
            token.as_deref(),
            raw_token.as_deref(),
            entry_status(kind),
        );
        let (victims, live, mut log) = {
            let mut book = self.book.write().expect("book poisoned");
            book.remove(store_hash);
            book.insert(store_hash, fetched_at, token, raw_token, kind);
            // Spare the just-installed hash so the cap is met by dropping COLD
            // entries (AC#3) - the newest always survives.
            let victims = evict_over_cap(&mut book, self.max_entries.get(), Some(store_hash));
            // Taken before `book` is released, so appends land in mutation order and
            // a replay reproduces memory exactly.
            let log = self.index_log.lock().expect("index log poisoned");
            (victims, book.records.len(), log)
        };
        for victim in &victims {
            push_removal_record(&mut lines, victim);
        }
        self.append_index(&mut log, &lines, 1 + victims.len());
        let compact = log.file.is_some() && index_is_bloated(log.records, live);
        drop(log);
        if compact {
            self.compact_index(false);
        }
        self.delete_entry_files(victims);
    }

    /// Evict the oldest entries until the live count is at or below `max_entries`,
    /// deleting their `.nic` files. Used at startup to honour a lowered cap or trim
    /// a legacy over-cap dir. Unlike [`record_and_evict`] there is no
    /// just-installed entry to spare - it trims the plain oldest.
    fn trim_to_cap(&self) {
        let victims = {
            let mut book = self.book.write().expect("book poisoned");
            evict_over_cap(&mut book, self.max_entries.get(), None)
        };
        self.delete_entry_files(victims);
    }

    /// Delete the `.nic` files for a set of evicted store hashes. Called after the
    /// hashes are already gone from bookkeeping, so it cannot double-evict; a
    /// missing file (a crash window) is fine.
    fn delete_entry_files(&self, victims: Vec<String>) {
        for victim in victims {
            if let Some(path) = self.entry_path(&victim) {
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => eprintln!("narinfo-cache: evict entry: {err}"),
                }
            }
        }
    }

    /// Drop every NEGATIVE entry whose store hash `now_held` accepts, together
    /// with its `.nic` file, its bookkeeping record and its sidecar removal record,
    /// so a later fetch is a MISS that re-consults the inner (LAN+upstream) source
    /// instead of a negative HIT. Positives are never touched - a cached 200 is
    /// the truth regardless of holdings. Returns how many negatives were dropped.
    ///
    /// Serving reads the `.nic` file directly, so the delete must land before the
    /// bookkeeping removal ends to keep `book` the derived view it claims to be;
    /// the file delete therefore runs under the same call (after the locks). A
    /// negative still being written (a miss fetched a push-tick ago, whose install
    /// has not landed yet) is dropped from `pending` too - the gain always arrives
    /// at least one holdings push (\~200 ms) after the fetch that cached the miss,
    /// so an install racing the drop is a pathological window, and dropping the
    /// pending copy already covers its in-memory half.
    /// True if `store_hash` currently has an on-disk `.nic` file whose decoded kind is
    /// [`EntryKind::Positive`]. Guards [`drop_negatives`] against a stale sidecar entry
    /// (e.g. a torn tail that lost a negative-to-positive transition across restart).
    fn disk_entry_is_positive(&self, store_hash: &str) -> bool {
        let Some(path) = self.entry_path(store_hash) else {
            return false;
        };
        let Ok(Some(raw)) = read_bounded(&path, MAX_ENTRY_FILE_BYTES) else {
            return false;
        };
        matches!(Entry::decode(&raw), Some(entry) if entry.kind == EntryKind::Positive)
    }

    fn drop_negatives(&self, now_held: &dyn Fn(&str) -> bool) -> usize {
        let _publication = self.publication.lock().expect("publication poisoned");
        self.misses
            .lock()
            .expect("misses poisoned")
            .retain(|_, key| !now_held(key));
        // The in-memory half of a not-yet-written negative must not outlive the
        // on-disk one: a repeat request would otherwise be served from `pending`.
        for (hash, slot) in self
            .pending
            .lock()
            .expect("narinfo pending poisoned")
            .iter_mut()
        {
            if slot
                .as_ref()
                .is_some_and(|entry| entry.kind == EntryKind::Negative)
                && now_held(hash)
            {
                *slot = None;
            }
        }
        let victims = {
            let mut book = self.book.write().expect("book poisoned");
            let mut victims = Vec::new();
            let mut stale_positives = Vec::new();
            for hash in book.negative_store_hashes() {
                if !now_held(&hash) {
                    continue;
                }
                if self.disk_entry_is_positive(&hash) {
                    stale_positives.push(hash);
                } else {
                    victims.push(hash);
                }
            }
            for hash in stale_positives {
                if let Some(record) = book.records.get_mut(&hash) {
                    record.kind = EntryKind::Positive;
                }
            }
            if victims.is_empty() {
                return 0;
            }
            for victim in &victims {
                book.remove(victim);
            }
            let mut lines = String::new();
            for victim in &victims {
                push_removal_record(&mut lines, victim);
            }
            // Lock order `book` before `index_log`, exactly like `record_and_evict`.
            let mut log = self.index_log.lock().expect("index log poisoned");
            self.append_index(&mut log, &lines, victims.len());
            victims
        };
        let dropped = victims.len();
        self.delete_entry_files(victims);
        dropped
    }

    /// Rebuild bookkeeping from a full scan of every `.nic` (the cold/legacy path,
    /// used when the sidecar is absent, corrupt or over cap). O(entries) - the very cost
    /// the sidecar exists to spare a normal restart. Records positive AND negative
    /// entries so both count toward the cap.
    fn rebuild_from_scan(&self) {
        let Ok(dir) = std::fs::read_dir(&self.root) else {
            return;
        };
        let mut book = self.book.write().expect("book poisoned");
        for entry in dir.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "nic") {
                continue;
            }
            let Some(store_hash) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if safe_key(store_hash).is_none() {
                continue;
            }
            let Ok(Some(raw)) = read_bounded(&path, MAX_ENTRY_FILE_BYTES) else {
                // Unreadable or over the bound: an oversized entry cannot be a
                // file the write path produced, so skip it like a corrupt one.
                continue;
            };
            let Some(decoded) = Entry::decode(&raw) else {
                continue;
            };
            let (token, raw_token) = if decoded.kind == EntryKind::Positive {
                entry_tokens(&decoded.body)
            } else {
                (None, None)
            };
            book.remove(store_hash);
            book.insert(
                store_hash,
                decoded.fetched_at,
                token,
                raw_token,
                decoded.kind,
            );
        }
    }

    /// Blocking core of [`CorrelationStore::meta_for_token`]: the `token -> hash`
    /// index gives a candidate store_hash, and the authoritative answer is
    /// re-parsed from the actual `.nic` on disk so it cannot drift from the bytes.
    /// Checks the verbatim upstream token index first (preserving the authoritative
    /// `Compression` on the upstream's own URL), then the synthetic raw-URL token
    /// index (`<narhash-digest>.nar`, yielding `NarCompression::Raw`).
    /// The bounded read + decode here is the disk I/O the async trait impl runs
    /// off-worker (TASK-28).
    fn meta_for_token(
        &self,
        token: &str,
        classifier: Option<&crate::source::LanClassifier>,
    ) -> Option<NarMeta> {
        // TTL ASYMMETRY (intentional): unlike `fetch`, correlation does NOT honour
        // the positive TTL - a present positive entry yields correlation even past
        // 30 days. `token -> NarHash` is effectively immutable (the token embeds
        // the content-addressed FileHash or NarHash), so the mapping does not go
        // stale; and expiring it would drop a warm daemon back to the `UpstreamPath`
        // fallback, which a p2p-only wave-2 NarSource cannot resolve. So we keep it
        // available. See `warm_on_disk_correlation_survives_past_positive_ttl`.
        let (primary, raw) = {
            let book = self.book.read().expect("book poisoned");
            (
                book.token_index.get(token).cloned(),
                book.raw_token_index.get(token).cloned(),
            )
        };
        if let Some(store_hash) = primary
            && let Some(meta) = self.read_correlation(&store_hash, token, false, classifier)
        {
            return Some(meta);
        }
        if let Some(store_hash) = raw
            && let Some(meta) = self.read_correlation(&store_hash, token, true, classifier)
        {
            return Some(meta);
        }
        None
    }

    fn read_correlation(
        &self,
        store_hash: &str,
        token: &str,
        as_raw: bool,
        classifier: Option<&crate::source::LanClassifier>,
    ) -> Option<NarMeta> {
        let path = self.entry_path(store_hash)?;
        // Over the bound = corrupt/invalid (treated as absent), same as unreadable.
        let raw = read_bounded(&path, MAX_ENTRY_FILE_BYTES).ok()??;
        let entry = Entry::decode(&raw)?;
        if entry.kind != EntryKind::Positive {
            return None;
        }
        let c = crate::catalog::parse_correlation(&entry.body)?;
        // Confirm the file really backs THIS token (guards a stale index entry).
        let transport = if as_raw {
            if crate::rewrite::raw_url_token(c.nar_hash.as_str()).as_deref() != Some(token) {
                return None;
            }
            NarinfoTransport {
                compression: NarCompression::Raw,
            }
        } else {
            if c.token.as_str() != token {
                return None;
            }
            c.transport
        };
        Some(NarMeta {
            lan_only: classifier.is_some_and(|classify| classify(&entry.body)),
            nar_hash: NarHash::new(c.nar_hash.as_str()),
            nar_size: c.nar_size,
            transport,
            // Re-derived from the verbatim cached narinfo body: a warm-on-disk,
            // cold-in-memory node still recovers StorePath for announce-after-fetch
            // and raw-NAR upstream fallback. No NEW on-disk exposure - the `.nic`
            // already holds the verbatim narinfo carrying this StorePath.
            store_path: c.store_path,
        })
    }
}

#[async_trait]
impl NarinfoSource for NarinfoDiskCache {
    fn requires_fresh_authority(&self) -> bool {
        self.inner.requires_fresh_authority()
    }

    fn lan_classifier(self: std::sync::Arc<Self>) -> Option<crate::source::LanClassifier> {
        self.inner.clone().lan_classifier()
    }

    async fn fetch(&self, store_hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
        // A budget-less fetch (lone daemon / no downstream chain client): the
        // MISS path seeds the inner upstream from its own header_timeout.
        self.fetch_within(store_hash, None).await
    }

    async fn fetch_within(
        &self,
        store_hash: &StoreHash,
        budget: Option<std::time::Duration>,
    ) -> Result<UpstreamResponse, SourceError> {
        // A downstream caller waits for cache IO and metadata buffering too.
        // Bound its wait even if a blocking read or body cannot be interrupted.
        let lookup = self.lookup(store_hash, budget);
        match budget {
            None => lookup.await,
            Some(grant) => tokio::time::timeout(grant, lookup)
                .await
                .map_err(|_| SourceError::Upstream("narinfo cache deadline expired".into()))?,
        }
    }
}

impl NarinfoDiskCache {
    async fn lookup(
        &self,
        store_hash: &StoreHash,
        budget: Option<Duration>,
    ) -> Result<UpstreamResponse, SourceError> {
        // 1. Disk hit (fresh, valid): serve verbatim, upstream untouched.
        // The read + frame-decode + TTL check is blocking `std::fs`, so it runs
        // OFF the Tokio worker on a `spawn_blocking` thread (TASK-28) - the worker
        // stays free to poll other connections while a slow disk answers.
        let started = tokio::time::Instant::now();
        // A new upstream decision is required even if a signed custom
        // response was cached. Keep writes for durable raw URL correlation.
        if !self.requires_fresh_authority() {
            let pending = self
                .shared
                .pending
                .lock()
                .expect("narinfo pending poisoned")
                .get(store_hash.as_str())
                .and_then(Option::as_ref)
                .filter(|entry| self.shared.is_fresh(entry))
                .map(|entry| entry.as_ref().clone());
            let hit = match pending {
                Some(entry) => Some(entry),
                None => {
                    let key = store_hash.as_str().to_string();
                    self.disk_read(move |shared| shared.read_fresh(&key)).await
                }
            };
            if let Some(entry) = hit {
                return Ok(match entry.kind {
                    EntryKind::Positive => positive_response(entry.body),
                    EntryKind::Negative => negative_response(),
                });
            }
        }

        // 2. Miss: go to the inner source, FORWARDING the composing chain budget
        // (TASK-33) so the wrapped upstream shares the end-to-end deadline rather
        // than starting a fresh per-hop timeout behind the cache.
        let read_ms = started.elapsed().as_millis() as u64;
        let miss = Miss::start(&self.shared, store_hash.as_str());
        let budget = budget.map(|grant| grant.saturating_sub(started.elapsed()));
        if budget == Some(Duration::ZERO) {
            return Err(SourceError::Upstream(
                "narinfo cache deadline expired".into(),
            ));
        }
        let resp = self.inner.fetch_within(store_hash, budget).await?;
        let status = resp.status;
        let delegated = resp.headers.contains_key(DELEGATED_404);
        let inner_ms = started.elapsed().as_millis() as u64 - read_ms;

        // A DELEGATED 404 (no peer holds the path, the upstream was never asked) is a
        // statement about the LAN's current holdings, not about the upstream this cache
        // fronts - it is never cached, so a peer that gains the path is picked up at once,
        // and the cold narinfo burst pays no disk writes for it.
        if status == 404 && !delegated {
            // Negative cache the absence off-worker (the install touches disk), then
            // return a fresh 404. The `fetched_at` stamp is read here (cheap, in
            // memory) BEFORE the blocking install so ordering is unchanged.
            let entry = Entry {
                kind: EntryKind::Negative,
                fetched_at: self.shared.clock.now_unix_secs(),
                body: Vec::new(),
            };
            miss.if_current(|| self.install_in_background(store_hash, entry));
            return Ok(negative_response());
        }

        if status != 200 {
            // 403/5xx are transient; never cached, forwarded verbatim.
            return Ok(resp);
        }

        // A 200: buffer the body so we can validate before caching AND serve it.
        // Bounded (codex re-gate): the `Limited` READER stops at MAX_NARINFO_BYTES,
        // so the cache layer bounds memory too (its inner source may stream). This
        // is the CACHE-LAYER guard, independent of the serving layer.
        let headers = resp.headers.clone();
        let bytes = http_body_util::Limited::new(resp.body, crate::source::MAX_NARINFO_BYTES)
            .collect()
            .await
            .map_err(|e| {
                SourceError::Upstream(format!(
                    "reading narinfo body (or exceeds {} B): {e}",
                    crate::source::MAX_NARINFO_BYTES
                ))
            })?
            .to_bytes();

        // VALIDATE-THEN-RENAME: a truncated/short narinfo is not well-formed, so
        // it never enters the cache. It is still passed through to the client
        // (which re-verifies), but the next request refetches rather than serving
        // poison from disk.
        //
        // NEVER cache a response the serving layer will FAIL CLOSED on (codex
        // re-gate): a 200 the server turns into a 502 (unsupported transfer-coding
        // OR a malformed Connection header) must not be cached, or request #2 would
        // be a HIT serving 200 - an error response smuggled in as a positive. The
        // synthesised cache-hit response drops those headers, which is exactly how
        // the divergence would leak. Gate insertion on the SAME predicate the
        // server uses, so a fully-received, well-formed, servable 200 - and only
        // that - is cached.
        let cacheable =
            is_well_formed_narinfo(&bytes) && !crate::source::headers_must_fail_closed(&headers);
        if cacheable {
            // The install (tmp write + rename + the sidecar append) is disk I/O:
            // run it OFF the worker (TASK-28). The exact same ordered
            // sequence executes inside the closure - only the THREAD changes.
            let entry = Entry {
                kind: EntryKind::Positive,
                fetched_at: self.shared.clock.now_unix_secs(),
                body: bytes.to_vec(),
            };
            self.install_in_background(store_hash, entry);
            tracing::debug!(
                target: "request_timing",
                read_ms,
                inner_ms,
                "NARINFO-CACHE-MISS"
            );
        } else {
            eprintln!(
                "narinfo-cache: upstream narinfo not cacheable ({} bytes); not caching",
                bytes.len()
            );
        }

        // Serve the upstream bytes verbatim regardless of caching outcome,
        // preserving the upstream headers.
        Ok(UpstreamResponse {
            status: 200,
            headers,
            body: crate::body::full(bytes),
            source: None,
        })
    }
}

#[async_trait]
impl CorrelationStore for NarinfoDiskCache {
    async fn meta_for_token(&self, token: &str) -> Option<NarMeta> {
        // The correlation lookup re-reads and re-parses the `.nic` from disk, so
        // it runs OFF the Tokio worker (TASK-28): a slow disk here must not stall
        // the `/nar/<token>` request path. The blocking core lives on `Shared`;
        // the semantics (index candidate -> authoritative re-parse, TTL-immune)
        // are unchanged - only the thread differs.
        let token = token.to_string();
        let classifier = self.inner.clone().lan_classifier();
        self.disk_read(move |shared| shared.meta_for_token(&token, classifier.as_ref()))
            .await
    }
}

/// Whether `body` is a well-formed narinfo: all mandatory signed/transport
/// fields present and parseable. A mid-body truncation drops trailing fields
/// (typically `Sig:`), so it fails here - which is exactly the poisoning guard.
///
/// `References:` may be empty (a leaf path) so only its PRESENCE is required.
/// `Deriver:`/`CA:`/`Compression:`/`FileHash:`/`FileSize:` are optional and not
/// checked. We do NOT verify the signature cryptographically (the client is the
/// arbiter, S1) - but we DO require a `Sig:` line to be PRESENT: it is the last
/// line of a cache.nixos.org-style narinfo, so its presence is the cheapest
/// reliable "not truncated at the tail" signal for the signed upstreams wave 1
/// targets. Consequence (documented in the module header): a legitimately
/// UNSIGNED narinfo fails here and is never cached. Decoupling the two is a
/// wave-2 follow-up.
pub fn is_well_formed_narinfo(body: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(body) else {
        return false;
    };
    let mut store_path = false;
    let mut url = false;
    let mut nar_hash = false;
    let mut nar_size = false;
    let mut sig = false;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("StorePath:") {
            store_path |= !v.trim().is_empty();
        } else if let Some(v) = line.strip_prefix("URL:") {
            url |= !v.trim().is_empty();
        } else if let Some(v) = line.strip_prefix("NarHash:") {
            nar_hash |= v.trim().starts_with("sha256:") && v.trim().len() > "sha256:".len();
        } else if let Some(v) = line.strip_prefix("NarSize:") {
            nar_size |= v.trim().parse::<u64>().is_ok();
        } else if let Some(v) = line.strip_prefix("Sig:") {
            sig |= !v.trim().is_empty();
        }
    }
    // References is not required: a leaf path has none, and Nix reads an absent line as
    // the empty set.
    store_path && url && nar_hash && nar_size && sig
}

/// Reject a store hash that is not a valid Nix store-path hash. A real hash is
/// EXACTLY [`STORE_HASH_LEN`] characters from the [`NIX_BASE32`] alphabet, so any
/// separator, dot, wrong length, NUL, non-base32 letter (`e o u t`), uppercase or
/// non-ASCII is hostile or malformed and bypasses the cache (task-13: the
/// containment guard AND the "non-base32 / wrong-length rejected" claim). Enforced
/// here rather than approximated with `[0-9a-z]` so the claim is exactly true.
fn safe_key(store_hash: &str) -> Option<String> {
    is_valid_store_hash_bytes(store_hash.as_bytes()).then(|| store_hash.to_string())
}

/// Reject oversized files before allocation and cap the read itself in case
/// the file grows or reports an inaccurate size. One extra byte detects overflow.
fn read_bounded(path: &Path, bound: usize) -> std::io::Result<Option<Vec<u8>>> {
    // NONBLOCK avoids waiting for a FIFO writer before we can check the type.
    let file = std::fs::File::from(open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "expected a regular cache file",
        ));
    }
    let len = metadata.len();
    if len > bound as u64 {
        return Ok(None);
    }
    let mut raw = Vec::with_capacity(len as usize);
    file.take((bound as u64).saturating_add(1))
        .read_to_end(&mut raw)?;
    Ok((raw.len() <= bound).then_some(raw))
}

/// Evict the oldest entries (smallest `(fetched_at, store_hash)`) from `book`
/// until its live count is at or below `cap`, returning the evicted store hashes
/// so the caller can delete their `.nic` files. `spare` (the just-installed hash,
/// or `None` at startup trim) is never chosen as a victim, so an install's own new
/// entry always survives its own eviction pass. The `.nic` deletion is the
/// caller's job (done outside the lock); this only mutates `book`.
fn evict_over_cap(book: &mut Bookkeeping, cap: usize, spare: Option<&str>) -> Vec<String> {
    let mut victims = Vec::new();
    while book.records.len() > cap {
        let Some(victim) = book
            .lru
            .iter()
            .find(|(_, h)| spare != Some(h.as_str()))
            .cloned()
        else {
            break; // only the spared entry remains
        };
        book.remove(&victim.1);
        victims.push(victim.1);
    }
    victims
}

/// Whether a sidecar log of `records` records for `live` entries is due for
/// compaction: past twice the live set plus slack, so the log stays O(live).
fn index_is_bloated(records: usize, live: usize) -> bool {
    records > 2 * live + INDEX_COMPACT_SLACK
}

/// The HTTP status a cache entry kind records on the wire and in the sidecar
/// (the framing and the index agree on 200/404).
fn entry_status(kind: EntryKind) -> u16 {
    match kind {
        EntryKind::Positive => 200,
        EntryKind::Negative => 404,
    }
}

/// Extract `(upstream_token, raw_token)` from a positive narinfo body.
/// `raw_token` is `Some(<narhash-digest>.nar)` when distinct from `upstream_token`
/// (when they coincide, the primary `token_index` already maps it).
fn entry_tokens(body: &[u8]) -> (Option<String>, Option<String>) {
    let Some(c) = crate::catalog::parse_correlation(body) else {
        return (None, None);
    };
    let token = c.token.as_str().to_string();
    let raw_token = crate::rewrite::raw_url_token(c.nar_hash.as_str())
        .filter(|raw| raw != &token && !raw.contains(['\t', '\n', '\r']));
    (Some(token), raw_token)
}

/// Append the sidecar install record for `store_hash` to `out`. Layout:
/// `+\t<hash>\t<fetched_at>\t<token>\t<raw_token>\t<status>` - `raw_token` and
/// `status` are the LAST two columns (neither contains a tab), so a `token`
/// containing a tab still round-trips (the reader splits the tail from the right).
fn push_install_record(
    out: &mut String,
    store_hash: &str,
    fetched_at: u64,
    token: Option<&str>,
    raw_token: Option<&str>,
    status: u16,
) {
    out.push_str("+\t");
    out.push_str(store_hash);
    out.push('\t');
    out.push_str(&fetched_at.to_string());
    out.push('\t');
    out.push_str(token.unwrap_or(""));
    out.push('\t');
    out.push_str(raw_token.unwrap_or(""));
    out.push('\t');
    out.push_str(&status.to_string());
    out.push('\n');
}

/// Append the sidecar removal record for `store_hash` to `out`.
fn push_removal_record(out: &mut String, store_hash: &str) {
    out.push_str("-\t");
    out.push_str(store_hash);
    out.push('\n');
}

/// Replay a sidecar log into bookkeeping. A final line without its newline is a
/// torn append and is ignored; bad magic or any other malformed line rejects the
/// whole log (`None`, forcing the rescan) rather than trusting part of it. A
/// repeated install record replaces the earlier one, as the live install did.
fn replay_index(raw: &[u8]) -> Option<Bookkeeping> {
    let complete = raw
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(&raw[..0], |end| &raw[..=end]);
    let text = std::str::from_utf8(complete).ok()?;
    let mut lines = text.split_terminator('\n');
    if lines.next()? != INDEX_MAGIC {
        return None;
    }
    let mut book = Bookkeeping::default();
    for line in lines {
        // Account for the newline stripped by split_terminator. Older
        // writers could index arbitrary upstream strings. Rescan the
        // authoritative entries through the bounded parser in that case.
        if line.len() >= MAX_INDEX_RECORD_BYTES {
            return None;
        }
        let (op, rest) = line.split_once('\t')?;
        match op {
            "+" => {
                let mut cols = rest.splitn(3, '\t');
                let store_hash = safe_key(cols.next()?)?;
                let fetched_at = cols.next()?.parse::<u64>().ok()?;
                // The tail is `<token>\t<raw_token>\t<status>`: split from the RIGHT
                // so a token containing a tab survives, exactly as the writer intended.
                let (before_status, status) = cols.next()?.rsplit_once('\t')?;
                let (token, raw_token) = before_status.rsplit_once('\t')?;
                if token.len() > crate::catalog::MAX_TOKEN_BYTES
                    || raw_token.len() > crate::catalog::MAX_NAR_HASH_BYTES + ".nar".len()
                {
                    return None;
                }
                let kind = match status {
                    "200" => EntryKind::Positive,
                    "404" => EntryKind::Negative,
                    _ => return None,
                };
                let token = (!token.is_empty()).then(|| token.to_string());
                let raw_token = (!raw_token.is_empty()).then(|| raw_token.to_string());
                book.remove(&store_hash);
                book.insert(&store_hash, fetched_at, token, raw_token, kind);
            }
            "-" => book.remove(&safe_key(rest)?),
            _ => return None,
        }
    }
    Some(book)
}

/// First index of `needle` in `haystack`, or `None`.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Build a 200 response carrying the verbatim narinfo body.
///
/// Header asymmetry, stated so it is not mistaken for a bug: a disk HIT
/// synthesises minimal headers here, whereas a cache MISS forwards the upstream
/// headers. This is immaterial to narinfo semantics - byte-verbatimness is a
/// property of the BODY (which is exactly preserved), and the serving layer
/// re-derives `Content-Length` from the bytes it emits regardless.
fn positive_response(body: Vec<u8>) -> UpstreamResponse {
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        "text/x-nix-narinfo".parse().unwrap(),
    );
    headers.insert(http::header::CONTENT_LENGTH, body.len().into());
    UpstreamResponse {
        status: 200,
        headers,
        body: crate::body::full(bytes::Bytes::from(body)),
        source: None,
    }
}

/// Build a 404 response for a negatively-cached absent path.
fn negative_response() -> UpstreamResponse {
    let mut headers = http::HeaderMap::new();
    headers.insert(http::header::CONTENT_TYPE, "text/plain".parse().unwrap());
    UpstreamResponse {
        status: 404,
        headers,
        body: crate::body::empty(),
        source: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &[u8] = b"StorePath: /nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x\n\
URL: nar/1abc.nar.xz\n\
Compression: xz\n\
FileHash: sha256:0000\n\
FileSize: 100\n\
NarHash: sha256:1b2c3d\n\
NarSize: 4096\n\
References: \n\
Sig: k:AAAA==\n";

    #[test]
    fn well_formed_accepts_a_complete_narinfo() {
        assert!(is_well_formed_narinfo(GOOD));
    }

    // ---- TASK-29: default-on cache-dir resolution -------------------------

    #[test]
    fn resolve_disabled_beats_an_explicit_dir_and_the_env() {
        // `--no-narinfo-cache` wins over everything (the caller has already
        // rejected the contradictory combination, so this is an honest opt-out).
        let env = |_: &str| Some("/home/u".to_string());
        assert_eq!(
            resolve_narinfo_cache_dir(Some("/srv/cache"), true, env),
            NarinfoCacheChoice::Disabled
        );
    }

    #[test]
    fn resolve_explicit_dir_is_honoured_verbatim() {
        // An explicit dir is used as-is and does NOT consult the environment.
        let env = |_: &str| panic!("explicit dir must not read the environment");
        assert_eq!(
            resolve_narinfo_cache_dir(Some("/srv/cache"), false, env),
            NarinfoCacheChoice::Explicit(PathBuf::from("/srv/cache"))
        );
    }

    #[test]
    fn resolve_default_prefers_xdg_state_home() {
        let env = |k: &str| match k {
            "XDG_STATE_HOME" => Some("/xdg/state".to_string()),
            "HOME" => Some("/home/u".to_string()),
            _ => None,
        };
        assert_eq!(
            resolve_narinfo_cache_dir(None, false, env),
            NarinfoCacheChoice::Default(PathBuf::from("/xdg/state/nix-p2p/narinfo"))
        );
    }

    #[test]
    fn resolve_default_falls_back_to_home_local_state() {
        let env = |k: &str| match k {
            "HOME" => Some("/home/u".to_string()),
            _ => None,
        };
        assert_eq!(
            resolve_narinfo_cache_dir(None, false, env),
            NarinfoCacheChoice::Default(PathBuf::from("/home/u/.local/state/nix-p2p/narinfo"))
        );
    }

    #[test]
    fn resolve_ignores_relative_or_empty_xdg_state_home() {
        // A relative (spec-invalid) or empty XDG_STATE_HOME must not be trusted;
        // fall back to HOME rather than root a cache at a relative path.
        for bad in ["relative/state", ""] {
            let env = move |k: &str| match k {
                "XDG_STATE_HOME" => Some(bad.to_string()),
                "HOME" => Some("/home/u".to_string()),
                _ => None,
            };
            assert_eq!(
                resolve_narinfo_cache_dir(None, false, env),
                NarinfoCacheChoice::Default(PathBuf::from("/home/u/.local/state/nix-p2p/narinfo")),
                "bad XDG_STATE_HOME {bad:?} must fall back to HOME"
            );
        }
    }

    #[test]
    fn resolve_relative_home_yields_no_default() {
        // A relative HOME is as untrustworthy as a relative XDG base.
        let env = |k: &str| match k {
            "HOME" => Some("relative/home".to_string()),
            _ => None,
        };
        assert_eq!(
            resolve_narinfo_cache_dir(None, false, env),
            NarinfoCacheChoice::NoDefault
        );
    }

    #[test]
    fn resolve_no_home_no_xdg_yields_no_default() {
        // Nowhere sensible to put a default -> run pure-upstream (never guess).
        let env = |_: &str| None;
        assert_eq!(
            resolve_narinfo_cache_dir(None, false, env),
            NarinfoCacheChoice::NoDefault
        );
    }

    // ---- TASK-29: choice -> live layer, the shared fatal/soft-fail policy --------

    fn a_upstream() -> std::sync::Arc<dyn NarinfoSource> {
        std::sync::Arc::new(NoopSource)
    }
    fn a_clock() -> std::sync::Arc<dyn Clock> {
        std::sync::Arc::new(SystemClock)
    }
    fn unique_tmp(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "nixp2p-layer-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn build_layer_disabled_and_no_default_pass_through() {
        assert!(matches!(
            build_narinfo_layer(NarinfoCacheChoice::Disabled, a_upstream(), a_clock()),
            NarinfoLayer::PassThrough {
                reason: PassThroughReason::Disabled,
                ..
            }
        ));
        assert!(matches!(
            build_narinfo_layer(NarinfoCacheChoice::NoDefault, a_upstream(), a_clock()),
            NarinfoLayer::PassThrough {
                reason: PassThroughReason::NoDefault,
                ..
            }
        ));
    }

    #[test]
    fn build_layer_default_dir_opens_to_cached() {
        let dir = unique_tmp("ok");
        let layer = build_narinfo_layer(
            NarinfoCacheChoice::Default(dir.clone()),
            a_upstream(),
            a_clock(),
        );
        match layer {
            NarinfoLayer::Cached { dir: got, .. } => assert_eq!(got, dir),
            other => panic!(
                "expected Cached, got a different variant: {other:?}",
                other = variant(&other)
            ),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_layer_default_dir_that_cannot_open_soft_fails() {
        // Root the "dir" UNDER a regular file: create_dir_all fails (ENOTDIR), and a
        // DEFAULT dir must soft-fail to pure-upstream rather than abort.
        let file = unique_tmp("file");
        std::fs::write(&file, b"x").unwrap();
        let bogus = file.join("subdir");
        assert!(matches!(
            build_narinfo_layer(NarinfoCacheChoice::Default(bogus), a_upstream(), a_clock()),
            NarinfoLayer::PassThrough {
                reason: PassThroughReason::DefaultOpenFailed { .. },
                ..
            }
        ));
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn build_layer_explicit_dir_that_cannot_open_is_fatal() {
        // The SAME un-openable path, but EXPLICIT, is fatal (the operator asked).
        let file = unique_tmp("file");
        std::fs::write(&file, b"x").unwrap();
        let bogus = file.join("subdir");
        assert!(matches!(
            build_narinfo_layer(NarinfoCacheChoice::Explicit(bogus), a_upstream(), a_clock()),
            NarinfoLayer::ExplicitOpenFailed { .. }
        ));
        let _ = std::fs::remove_file(&file);
    }

    /// A tiny variant label so a failed `build_layer_*` assertion prints WHICH
    /// variant it got (the layer holds trait objects, so it is not `Debug`).
    fn variant(layer: &NarinfoLayer) -> &'static str {
        match layer {
            NarinfoLayer::Cached { .. } => "Cached",
            NarinfoLayer::PassThrough { .. } => "PassThrough",
            NarinfoLayer::ExplicitOpenFailed { .. } => "ExplicitOpenFailed",
        }
    }

    #[test]
    fn a_leaf_narinfo_without_references_is_cacheable() {
        let real = include_bytes!("../tests/real-corpus/coreutils.narinfo");
        assert!(is_well_formed_narinfo(real));
    }

    #[test]
    fn well_formed_rejects_a_mid_body_truncation() {
        // Cut off before the Sig line: the poisoning case AC#4 guards.
        let truncated = b"StorePath: /nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x\n\
URL: nar/1abc.nar.xz\n\
NarHash: sha256:1b2c3d\n\
NarSize: 40";
        assert!(!is_well_formed_narinfo(truncated));
    }

    #[test]
    fn frame_roundtrips_verbatim_including_the_body() {
        let entry = Entry {
            kind: EntryKind::Positive,
            fetched_at: 123,
            body: GOOD.to_vec(),
        };
        let decoded = Entry::decode(&entry.encode()).expect("decodes");
        assert_eq!(
            decoded.body, GOOD,
            "body must survive the frame byte-for-byte"
        );
        assert_eq!(decoded.fetched_at, 123);
        assert_eq!(decoded.kind, EntryKind::Positive);
    }

    #[test]
    fn frame_rejects_a_length_mismatch() {
        let mut raw = Entry {
            kind: EntryKind::Positive,
            fetched_at: 1,
            body: GOOD.to_vec(),
        }
        .encode();
        // Lop a byte off the body: body_len no longer matches -> corrupt.
        raw.pop();
        assert!(Entry::decode(&raw).is_none());
    }

    // A canonical valid 32-char nix-base32 store hash (no e/o/u/t).
    const VALID_KEY: &str = "0a0lslqb6gbqnj6xqjlaljjqg6kgb3wz";

    #[test]
    fn safe_key_rejects_traversal() {
        assert!(safe_key("../etc/passwd").is_none());
        assert!(safe_key("a/b").is_none());
        assert!(safe_key("a.b").is_none());
        assert!(safe_key("UPPER").is_none());
        assert_eq!(safe_key(VALID_KEY).as_deref(), Some(VALID_KEY));
    }

    #[test]
    fn safe_key_enforces_nix_base32_alphabet_and_length() {
        assert_eq!(VALID_KEY.len(), STORE_HASH_LEN);
        assert!(safe_key(VALID_KEY).is_some());
        // Wrong length (a store hash is EXACTLY 32): reject shorter and longer.
        assert!(safe_key(&VALID_KEY[..31]).is_none(), "31 chars must reject");
        assert!(
            safe_key(&format!("{VALID_KEY}0")).is_none(),
            "33 chars must reject"
        );
        // Non-base32 letters e/o/u/t (correct length) must reject.
        for bad in ['e', 'o', 'u', 't'] {
            let key: String = std::iter::once(bad)
                .chain(VALID_KEY.chars().skip(1))
                .collect();
            assert_eq!(key.len(), STORE_HASH_LEN);
            assert!(safe_key(&key).is_none(), "nix-base32 must reject {bad:?}");
        }
        // NUL, uppercase and unicode (correct length) must reject.
        assert!(safe_key(&format!("{}\0", &VALID_KEY[..31])).is_none());
        assert!(safe_key(&VALID_KEY.to_uppercase()).is_none());
        let unicode: String = std::iter::once('é')
            .chain(VALID_KEY.chars().skip(1))
            .collect();
        assert!(safe_key(&unicode).is_none(), "non-ascii must reject");
    }

    /// PROPERTY (TASK-112): the safe_key CONTAINMENT invariant, over generated
    /// inputs biased to hit BOTH branches (arbitrary strings; exact-length
    /// base32; length-32 lowercase that may include the out-of-alphabet e/o/u/t;
    /// a trailing slash). The independent claim is the SECURITY consequence, not
    /// a restatement of the alphabet test: an ACCEPTED key can never contain a
    /// path separator, `.`, or NUL, so it can never escape the cache root when
    /// joined to a directory. It also pins the equivalence acceptance <=> (exact
    /// STORE_HASH_LEN AND every byte in NIX_BASE32), whose length half bites if
    /// the `!= STORE_HASH_LEN` guard is ever loosened. Determinism via
    /// `crate::prop_support::runner` (fixed seed in `just cargo-test`).
    #[test]
    fn prop_safe_key_containment_and_acceptance() {
        use proptest::prelude::*;
        let inputs = prop_oneof![
            ".*",
            "[0-9abcdfghijklmnpqrsvwxyz]{32}",
            // All-base32 but VARYING length (30..=34): the only inputs that
            // isolate the exact-length guard - a WRONG-length in-alphabet key
            // must still be rejected, so loosening `len != STORE_HASH_LEN` bites
            // here and nowhere the alphabet check would already catch it.
            "[0-9abcdfghijklmnpqrsvwxyz]{30,34}",
            "[a-z]{32}",
            "[0-9a-z]{31}/",
        ];
        crate::prop_support::runner()
            .run(&inputs, |s| {
                let accepted = super::safe_key(&s);
                let alphabet_ok = s.as_bytes().iter().all(|b| super::NIX_BASE32.contains(b));
                let length_ok = s.len() == super::STORE_HASH_LEN;
                match accepted {
                    Some(key) => {
                        // Acceptance <=> exact length AND every byte in-alphabet.
                        prop_assert!(
                            length_ok,
                            "accepted a {}-byte key (want {})",
                            s.len(),
                            super::STORE_HASH_LEN
                        );
                        prop_assert!(alphabet_ok, "accepted a non-base32 key {s:?}");
                        // The returned key is the input verbatim and can never
                        // name anything but a leaf under the cache root.
                        prop_assert_eq!(&key, &s);
                        prop_assert!(
                            !key.contains('/') && !key.contains('.') && !key.contains('\0'),
                            "accepted key {key:?} could escape the cache root"
                        );
                    }
                    None => {
                        // Rejection <=> wrong length OR a non-base32 byte.
                        prop_assert!(
                            !(length_ok && alphabet_ok),
                            "rejected a well-formed key {s:?}"
                        );
                    }
                }
                Ok(())
            })
            .unwrap();
    }

    /// Named example (AC#4): a length-32 all-base32 string with a `/` swapped in
    /// at a valid-alphabet position is impossible, but a 33-char base32-ish key
    /// and a slash-bearing key are the two shapes the length + containment claims
    /// pin. Locks them without proptest.
    #[test]
    fn example_safe_key_rejects_overlong_and_slash() {
        assert!(safe_key("0a0lslqb6gbqnj6xqjlaljjqg6kgb3wz0").is_none()); // 33 chars
        assert!(safe_key("0a0lslqb6gbqnj6xqjlaljjqg6kgb3w/").is_none()); // slash
        assert_eq!(safe_key(VALID_KEY).as_deref(), Some(VALID_KEY));
    }

    // ---- AC#3 fuzz: cache-key path traversal must never escape root ---------

    /// A tiny deterministic PRNG (xorshift64*) so the fuzz is seeded and
    /// reproducible - no `rand`/`proptest` dependency, no Date/entropy flakiness.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// Build one hostile cache-key candidate from the seed: traversal sequences,
    /// absolute paths, separators, NULs, dots, uppercase, unicode, and absurd
    /// lengths - the AC#3 "path-traversal fuzz on cache keys" corpus.
    fn hostile_key(rng: &mut Rng) -> String {
        const POISON: &[&str] = &[
            "..",
            "../",
            "..%2f",
            "..\\",
            "/",
            "//",
            "/etc/passwd",
            ".",
            "./",
            "a/b",
            "a.b",
            "\0",
            "%00",
            "UP",
            "ﬁ",
            "é",
            " ",
            "\n",
            "\t",
            ":",
            "*",
            "nar/x",
            "..;/",
        ];
        let mut s = String::new();
        let parts = 1 + rng.below(6);
        for _ in 0..parts {
            match rng.below(3) {
                // a legit base32 fragment ...
                0 => {
                    for _ in 0..rng.below(8) {
                        let alphabet = b"0123456789abcdefghijklmnpqrsvwxyz";
                        s.push(alphabet[rng.below(alphabet.len())] as char);
                    }
                }
                // ... spliced with a poison token (the traversal attempt) ...
                1 => s.push_str(POISON[rng.below(POISON.len())]),
                // ... or an absurdly long run.
                _ => s.push_str(&"a".repeat(rng.below(600))),
            }
        }
        s
    }

    #[test]
    fn fuzz_hostile_cache_keys_never_escape_root() {
        let dir = TempCacheDir::new("hostile-keys");
        let root = dir.path().to_owned();
        let shared = cache_with_cap(&root, DEFAULT_MAX_ENTRIES).shared;
        let mut rng = Rng(0x1234_5678_9abc_def0);
        let mut accepted = 0usize;
        for _ in 0..20_000 {
            let key = hostile_key(&mut rng);
            match shared.entry_path(&key) {
                None => {} // rejected: never touches the filesystem
                Some(path) => {
                    accepted += 1;
                    // If accepted, safe_key already guaranteed a single ascii
                    // [0-9a-z] component. Prove containment structurally: the
                    // parent is exactly root and the file name has no separators
                    // and no traversal component.
                    assert_eq!(
                        path.parent(),
                        Some(root.as_path()),
                        "accepted key {key:?} escaped root: {path:?}"
                    );
                    assert_eq!(
                        path.components().count(),
                        root.components().count() + 1,
                        "accepted key {key:?} added more than one component: {path:?}"
                    );
                    let name = path.file_name().unwrap().to_str().unwrap();
                    assert!(name.ends_with(".nic"));
                    assert!(!name.contains('/') && !name.contains('\\') && name != "..");
                    assert!(path.starts_with(&root));
                }
            }
        }
        // Non-vacuous: a valid base32 key IS accepted (the fuzz can produce one).
        assert_eq!(
            shared
                .entry_path("0a0lslqb6gbqnj6xqjlaljjqg6kgb3wz")
                .unwrap(),
            root.join("0a0lslqb6gbqnj6xqjlaljjqg6kgb3wz.nic"),
        );
        // And the corpus really did probe both branches.
        assert!(
            accepted < 20_000,
            "fuzz must reject SOME hostile keys (else vacuous), accepted {accepted}"
        );
    }

    // ---- AC#3 fuzz: arbitrary well-formed narinfos survive byte-identical ---

    /// Generate a well-formed narinfo with random field ORDERING, random unknown
    /// fields, multiple `Sig:` lines, empty `References`, and mixed line endings.
    /// This extends task-8's byte-verbatim property to a fuzzed corpus.
    ///
    /// SCOPE (codex re-gate): this is a UNIT-level identity fuzz over the two
    /// transforms the daemon applies to a narinfo - `rewrite::apply` (identity in
    /// wave 1) and the disk-cache frame encode/decode. It does NOT fetch through a
    /// daemon chain. CHAIN-level byte-identity of a real narinfo (and its NAR)
    /// through daemon x N is covered by the e2e `chain-s1-and-counts` scenario,
    /// which asserts the client-side NarHash matches the signed manifest through
    /// three hops. The two together cover "arbitrary fields survive" (here) and
    /// "survives the real chain" (e2e) without overclaiming either.
    fn random_narinfo(rng: &mut Rng) -> Vec<u8> {
        let mut fields: Vec<String> = vec![
            "StorePath: /nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x".into(),
            "URL: nar/1abc.nar.xz".into(),
            "NarHash: sha256:1b2c3d4e5f".into(),
            format!("NarSize: {}", rng.next() % 1_000_000),
            "References: ".into(),
            "Sig: nix-p2p-test-1:AAAA==".into(),
        ];
        // Random unknown fields (must survive verbatim).
        for _ in 0..rng.below(4) {
            fields.push(format!(
                "X-Unknown-{}: value {}",
                rng.next() % 99,
                rng.next() % 99
            ));
        }
        // Occasionally a second Sig line (multi-sig narinfos are valid).
        if rng.below(2) == 0 {
            fields.push("Sig: other-key-1:BBBB==".into());
        }
        // Optional transport fields in random spots.
        if rng.below(2) == 0 {
            fields.push("Compression: xz".into());
            fields.push("FileHash: sha256:9999".into());
            fields.push("FileSize: 1234".into());
        }
        // Shuffle (Fisher-Yates) so ordering is arbitrary.
        for i in (1..fields.len()).rev() {
            let j = rng.below(i + 1);
            fields.swap(i, j);
        }
        // Mixed line endings, but a trailing newline so the last field is intact.
        let sep = if rng.below(2) == 0 { "\n" } else { "\r\n" };
        let mut body = fields.join(sep);
        body.push('\n');
        body.into_bytes()
    }

    #[test]
    fn fuzz_well_formed_narinfos_roundtrip_byte_identical() {
        let mut rng = Rng(0xdead_beef_cafe_0001);
        let mut well_formed = 0usize;
        for _ in 0..5_000 {
            let body = random_narinfo(&mut rng);
            // The rewrite allowlist is identity (wave 1): bytes must be untouched.
            assert_eq!(
                crate::rewrite::apply(&body).as_ref(),
                body.as_slice(),
                "rewrite must be identity for {:?}",
                String::from_utf8_lossy(&body)
            );
            // Framed disk round-trip must preserve the body byte-for-byte.
            let entry = Entry {
                kind: EntryKind::Positive,
                fetched_at: 42,
                body: body.clone(),
            };
            let decoded =
                Entry::decode(&entry.encode()).expect("a well-formed narinfo frame must decode");
            assert_eq!(
                decoded.body, body,
                "body must survive the frame byte-for-byte"
            );
            if is_well_formed_narinfo(&body) {
                well_formed += 1;
            }
        }
        // Non-vacuous: the generator really does produce cacheable narinfos.
        assert!(
            well_formed > 0,
            "fuzz produced no well-formed narinfos - the property is vacuous"
        );
    }

    /// A no-op inner source so the fuzz can build a `NarinfoDiskCache` without a
    /// live upstream (it only exercises `entry_path`, never `fetch`).
    struct NoopSource;
    #[async_trait]
    impl NarinfoSource for NoopSource {
        async fn fetch(&self, _hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
            Err(SourceError::Upstream("noop".into()))
        }
    }

    /// Serves [`GOOD`] for any hash.
    struct GoodSource;
    #[async_trait]
    impl NarinfoSource for GoodSource {
        async fn fetch(&self, _hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
            Ok(UpstreamResponse {
                status: 200,
                headers: http::HeaderMap::new(),
                body: crate::body::full(bytes::Bytes::from_static(GOOD)),
                source: None,
            })
        }
    }

    /// Answers a plain 404 while the hash is still in `not_yet`, and [`GOOD`] once it
    /// is removed: models a LAN peer that admits a path some time after a first miss
    /// (the cache cannot tell a LAN answer from an upstream one - it only sees one
    /// `NarinfoSource`). Counts asks, so a test can prove a fetch consulted the
    /// source instead of a cached entry.
    struct LaterGoodSource {
        not_yet: Mutex<BTreeSet<String>>,
        asked: AtomicU64,
    }
    impl LaterGoodSource {
        fn new(not_yet: &[&str]) -> Self {
            Self {
                not_yet: Mutex::new(not_yet.iter().map(|h| h.to_string()).collect()),
                asked: AtomicU64::new(0),
            }
        }
        fn asked(&self) -> u64 {
            self.asked.load(Ordering::Relaxed)
        }
        /// The peer publishes the path (a holdings gain naming it arrives).
        fn publish(&self, hash: &str) {
            self.not_yet.lock().unwrap().remove(hash);
        }
    }
    #[async_trait]
    impl NarinfoSource for LaterGoodSource {
        async fn fetch(&self, hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
            let held = self.not_yet.lock().unwrap().contains(hash.as_str());
            self.asked.fetch_add(1, Ordering::Relaxed);
            if held {
                Ok(UpstreamResponse {
                    status: 404,
                    headers: http::HeaderMap::new(),
                    body: crate::body::empty(),
                    source: None,
                })
            } else {
                Ok(UpstreamResponse {
                    status: 200,
                    headers: http::HeaderMap::new(),
                    body: crate::body::full(bytes::Bytes::from_static(GOOD)),
                    source: None,
                })
            }
        }
    }

    fn fresh_root(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "nixp2p-nic-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    async fn body_bytes(response: UpstreamResponse) -> Vec<u8> {
        use http_body_util::BodyExt;
        response
            .body
            .collect()
            .await
            .expect("body collects")
            .to_bytes()
            .to_vec()
    }

    /// Bounded cache reads: an on-disk entry file LARGER than the entry bound is
    /// corrupt-or-hostile by construction (no write path can produce one - bodies are
    /// capped at the narinfo bound before install), so the read treats it as ABSENT:
    /// the fetch refetches from the inner source and the file is discarded, never
    /// read whole. RED on the old code: the unbounded `std::fs::read` swallowed the
    /// oversized frame and SERVED it - a >2 MiB "narinfo" padded with junk lines is
    /// still "well-formed" (the check is size-blind), so the fetch was a poisoned
    /// cache hit.
    #[tokio::test]
    async fn an_entry_file_over_the_bound_is_treated_as_absent_not_read_whole() {
        let root = fresh_root("oversize-entry");
        let hash = "0123456789abcdfghijklmnpqrsvwxyz";
        let source = std::sync::Arc::new(GoodSource);
        let cache =
            NarinfoDiskCache::new(&root, source.clone(), std::sync::Arc::new(SystemClock)).unwrap();
        // Warm: the real narinfo is cached on disk.
        assert_eq!(
            cache.fetch(&StoreHash::new(hash)).await.unwrap().status,
            200
        );
        cache.settled().await;
        let entry = root.join(format!("{hash}.nic"));
        assert!(entry.exists());
        // Corrupt-on-disk: replace it with a well-formed but OVERSIZED frame.
        let mut huge = GOOD.to_vec();
        huge.extend(std::iter::repeat_n(b'x', 3 * 1024 * 1024));
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_secs();
        let frame = format!(
            "NIXP2P-NARINFO-CACHE\t1\nfetched_at\t{now}\nstatus\t200\nbody_len\t{}\n\n",
            huge.len()
        );
        let mut raw = frame.into_bytes();
        raw.extend_from_slice(&huge);
        std::fs::write(&entry, &raw).unwrap();
        // The next fetch must MISS (treated as absent) and serve the inner bytes,
        // never the oversized frame; the refetch repopulates the file with the
        // real, in-bound entry.
        let served = cache.fetch(&StoreHash::new(hash)).await.unwrap();
        assert_eq!(served.status, 200);
        assert_eq!(
            body_bytes(served).await,
            GOOD,
            "an over-bound entry file must be a miss served from the source"
        );
        cache.settled().await;
        let size = std::fs::metadata(&entry).unwrap().len() as usize;
        assert!(
            size <= MAX_ENTRY_FILE_BYTES,
            "the refetch must repopulate an in-bound entry, got {size} B"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Bounded sidecar reads: a sidecar larger than its record-count bound cannot be
    /// a file this cache wrote, so startup UNTRUSTS it (treats it as invalid) and
    /// rebuilds bookkeeping from the bounded `.nic` scan. RED on the old code: the
    /// unbounded read replayed the oversized log, and the restarted cache answered
    /// from it - here, a phantom negative whose entry file does not exist.
    #[test]
    fn an_oversized_sidecar_is_untrusted_and_rebuilt_from_scan() {
        let root = fresh_root("oversize-sidecar");
        let hash = "0123456789abcdfghijklmnpqrsvwxyz";
        // A hand-written sidecar whose single record pads the token column far past
        // the byte bound. The `.nic` it names does not exist: only the sidecar claims
        // the entry.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_secs();
        let pad = "t".repeat(3 * 1024 * 1024);
        let record = format!("+\t{hash}\t{now}\t{pad}\t\t404\n");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(INDEX_FILE), format!("{INDEX_MAGIC}\n{record}")).unwrap();
        let source = std::sync::Arc::new(NoopSource);
        let cache = NarinfoDiskCache::with_max_entries(
            &root,
            source,
            std::sync::Arc::new(SystemClock),
            NonZeroUsize::new(1).expect("cap is nonzero"),
        )
        .unwrap();
        // Startup ignored the oversized sidecar: the scan found no entries, so the
        // phantom negative does not exist (the old code replayed the oversized log
        // and "found" it).
        assert_eq!(
            cache.invalidate_negatives(|h| h == hash),
            0,
            "an over-bound sidecar must be untrusted, not replayed"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// THE HOLDINGS-GAIN BITE. A non-delegated 404 (the upstream had no answer while
    /// no peer held the path) is negative-cached; the peer then admits the path (a
    /// holdings gain), the daemon invalidates the matching negative, and the SAME
    /// running consumer's next fetch consults the source and is served - instead of
    /// answering from the negative entry for the rest of NEGATIVE_TTL. A second,
    /// not-gained hash keeps its negative (precision: only the LAN-relevant absence
    /// is dropped). RED on the old code: the second fetch of the gained hash is a
    /// negative HIT that never asks the source, so `asked` stays at 2 and the status
    /// stays 404.
    #[tokio::test]
    async fn a_holdings_gain_invalidates_the_matching_negative_entry() {
        let root = fresh_root("gain");
        let gained = "0123456789abcdfghijklmnpqrsvwxyz"; // HELD: a valid base32 hash
        let still_absent = "zyxwvsrqpnmlkjihgfdcba9876543210"; // distinct, valid
        let source = std::sync::Arc::new(LaterGoodSource::new(&[gained, still_absent]));
        let cache =
            NarinfoDiskCache::new(&root, source.clone(), std::sync::Arc::new(SystemClock)).unwrap();
        // The miss: both hashes 404 and are negative-cached.
        let r1 = cache.fetch(&StoreHash::new(gained)).await.unwrap();
        assert_eq!(r1.status, 404);
        let r2 = cache.fetch(&StoreHash::new(still_absent)).await.unwrap();
        assert_eq!(r2.status, 404);
        assert_eq!(source.asked(), 2);
        cache.settled().await;
        // The peer publishes only `gained`: the invalidation drops exactly that
        // negative (the daemon maps the gained fingerprint to the store hash).
        let dropped = cache.invalidate_negatives(|hash| hash == gained);
        assert_eq!(dropped, 1, "only the gained hash's negative is dropped");
        source.publish(gained);
        // The same running consumer asks again and is served.
        let served = cache.fetch(&StoreHash::new(gained)).await.unwrap();
        assert_eq!(
            served.status, 200,
            "the gain must not be hidden by the negative"
        );
        assert_eq!(body_bytes(served).await, GOOD);
        assert_eq!(
            source.asked(),
            3,
            "the fetch consulted the source, not the cache"
        );
        // The not-gained hash is still negative-cached: no refetch.
        let still = cache.fetch(&StoreHash::new(still_absent)).await.unwrap();
        assert_eq!(still.status, 404);
        assert_eq!(source.asked(), 3, "an unrelated negative must survive");
        cache.settled().await;
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn perf04_inflight_negative_cannot_hide_a_holdings_gain() {
        struct DelayedMiss {
            inner: LaterGoodSource,
            decided: tokio::sync::Notify,
            release: tokio::sync::Notify,
        }
        #[async_trait]
        impl NarinfoSource for DelayedMiss {
            async fn fetch(&self, hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
                let answer = self.inner.fetch(hash).await?;
                if answer.status == 404 {
                    self.decided.notify_one();
                    self.release.notified().await;
                }
                Ok(answer)
            }
        }
        let dir = TempCacheDir::new("inflight-gain");
        let source = std::sync::Arc::new(DelayedMiss {
            inner: LaterGoodSource::new(&[VALID_KEY]),
            decided: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let cache =
            NarinfoDiskCache::new(dir.path(), source.clone(), std::sync::Arc::new(SystemClock))
                .unwrap();
        let key = StoreHash::new(VALID_KEY);
        let (first, ()) = tokio::join!(cache.fetch(&key), async {
            source.decided.notified().await;
            source.inner.publish(VALID_KEY);
            cache.invalidate_negatives(|hash| hash == VALID_KEY);
            source.release.notify_one();
        });
        first.unwrap();
        cache.settled().await;
        let next = cache.fetch(&key).await.unwrap();
        cache.settled().await;
        assert_eq!(next.status, 200, "late 404 survived a holdings gain");
        assert_eq!(source.inner.asked(), 2);
    }

    fn stalled_install_burst(replace: bool) {
        let dir = TempCacheDir::new("perf49");
        let cache = cache_with_cap(dir.path(), 256);
        let now = SystemClock.now_unix_secs();
        cache.shared.install(VALID_KEY, &positive(now));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(16)
            .build()
            .unwrap();
        // Hold every writer before rename. Even obsolete jobs for one key
        // retain their payloads and occupy workers until publication resumes.
        let stalled = cache.shared.publication.lock().unwrap();
        let hit = rt.block_on(async {
            for i in 0..128 {
                let key = key_n(if replace { 0 } else { i });
                cache.install_in_background(&StoreHash::new(key), positive(now));
            }
            tokio::time::timeout(
                Duration::from_secs(2),
                cache.fetch(&StoreHash::new(VALID_KEY)),
            )
            .await
        });
        let pending = cache.shared.pending.lock().unwrap().len();
        drop(stalled);
        drop(rt);
        assert!(
            (1..=8).contains(&pending),
            "{pending} pending cache entries"
        );
        assert!(
            matches!(hit, Ok(Ok(response)) if response.status == 200),
            "stalled installs starved an unrelated disk hit"
        );
        assert!(cache.shared.pending.lock().unwrap().is_empty());
    }

    #[test]
    fn perf49_distinct_installs_have_bounded_pending_entries() {
        stalled_install_burst(false);
    }

    #[test]
    fn perf49_replaced_installs_leave_capacity_for_reads() {
        stalled_install_burst(true);
    }

    #[test]
    fn perf49_saturated_installs_honor_replacement_and_invalidation() {
        let dir = TempCacheDir::new("perf49-saturated");
        let cache = cache_with_cap(dir.path(), 256);
        let rt = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let (release, blocked) = std::sync::mpsc::channel();
        let (ready, wait) = std::sync::mpsc::channel();
        rt.spawn_blocking(move || {
            ready.send(()).unwrap();
            let _ = blocked.recv();
        });
        wait.recv().unwrap();
        let now = SystemClock.now_unix_secs();
        rt.block_on(async {
            for i in 0..NarinfoDiskCache::MAX_DISK_INSTALLS {
                cache.install_in_background(
                    &StoreHash::new(key_n(i)),
                    Entry {
                        kind: EntryKind::Negative,
                        fetched_at: now,
                        body: Vec::new(),
                    },
                );
            }
            cache.install_in_background(&StoreHash::new(key_n(0)), positive(now));
            cache.invalidate_negatives(|key| key == key_n(1));
            // The invalidated worker is still queued and counts toward the limit.
            cache.install_in_background(&StoreHash::new(VALID_KEY), positive(now));
        });
        release.send(()).unwrap();
        drop(rt);
        assert_eq!(
            cache.shared.read_fresh(&key_n(0)).unwrap().kind,
            EntryKind::Positive
        );
        assert!(cache.shared.read_fresh(&key_n(1)).is_none());
        assert!(cache.shared.read_fresh(VALID_KEY).is_none());
        assert!(cache.shared.pending.lock().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn sec77_startup_does_not_reap_a_linked_staging_directory() {
        let dir = TempCacheDir::new("sec77");
        let victim = TempCacheDir::new("sec77-victim");
        std::fs::create_dir(dir.path()).unwrap();
        std::fs::create_dir(victim.path()).unwrap();
        let sentinel = victim.path().join("sentinel");
        std::fs::write(&sentinel, b"preserve").unwrap();
        std::os::unix::fs::symlink(victim.path(), dir.path().join(".tmp")).unwrap();
        let opened = NarinfoDiskCache::new(dir.path(), std::sync::Arc::new(NoopSource), a_clock());
        assert!(sentinel.exists(), "startup removed an unrelated file");
        assert!(opened.is_err(), "accepted a symlinked staging directory");
    }

    #[cfg(unix)]
    #[test]
    fn sec77_real_staging_under_a_linked_state_directory_is_reaped() {
        let dir = TempCacheDir::new("sec77-control");
        let state = dir.path().join("private");
        let link = dir.path().join("state");
        std::fs::create_dir_all(state.join("cache/.tmp")).unwrap();
        std::os::unix::fs::symlink(&state, &link).unwrap();
        let orphan = state.join("cache/.tmp/orphan");
        std::fs::write(&orphan, b"orphan").unwrap();
        let cache = cache_with_cap(&link.join("cache"), 2);
        assert!(!orphan.exists());
        cache
            .shared
            .install(VALID_KEY, &positive(SystemClock.now_unix_secs()));
        assert!(cache.shared.read_fresh(VALID_KEY).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn sec77_staging_collision_preserves_the_link_and_target() {
        let dir = TempCacheDir::new("sec77-collision");
        let cache = cache_with_cap(dir.path(), 2);
        let sentinel = dir.path().join("sentinel");
        std::fs::write(&sentinel, b"preserve").unwrap();
        let seq = cache.shared.tmp_seq.load(Ordering::Relaxed);
        let link = dir
            .path()
            .join(".tmp")
            .join(format!("{VALID_KEY}.{}.{seq}.tmp", std::process::id()));
        std::os::unix::fs::symlink(&sentinel, &link).unwrap();
        cache
            .shared
            .install(VALID_KEY, &positive(SystemClock.now_unix_secs()));
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"preserve");
        assert!(link.is_symlink());
        assert!(cache.shared.read_fresh(VALID_KEY).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn sec78_cache_reads_refuse_symlinked_leaves() {
        let dir = TempCacheDir::new("sec78");
        std::fs::create_dir(dir.path()).unwrap();
        let sentinel = dir.path().join("sentinel");
        std::fs::write(&sentinel, b"preserve").unwrap();
        assert_eq!(read_bounded(&sentinel, 8).unwrap().unwrap(), b"preserve");
        for path in [
            dir.path().join(INDEX_FILE),
            dir.path().join(format!("{VALID_KEY}.nic")),
        ] {
            std::os::unix::fs::symlink(&sentinel, &path).unwrap();
            assert!(
                !matches!(read_bounded(&path, 8), Ok(Some(_))),
                "followed {path:?}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sec78_cache_reads_bound_actual_bytes_when_metadata_underreports() {
        // procfs provides a finite regular file with zero advertised length.
        let path = Path::new("/proc/self/status");
        assert_eq!(std::fs::metadata(path).unwrap().len(), 0);
        assert!(matches!(read_bounded(path, 8), Ok(None)));
    }

    #[test]
    fn perf46_cancelled_lookups_do_not_drain_obsolete_reads_after_disk_recovery() {
        use std::sync::Arc;
        // A hit consults the clock after reading its entry. A correlation
        // consults the classifier after reparsing that same entry.
        #[derive(Default)]
        struct Reads {
            hits: AtomicU64,
            correlations: AtomicU64,
        }
        impl Clock for Reads {
            fn now_unix_secs(&self) -> u64 {
                self.hits.fetch_add(1, Ordering::Relaxed);
                1000
            }
        }
        #[async_trait]
        impl NarinfoSource for Reads {
            fn lan_classifier(self: Arc<Self>) -> Option<crate::source::LanClassifier> {
                Some(Arc::new(move |_| {
                    self.correlations.fetch_add(1, Ordering::Relaxed);
                    false
                }))
            }
            async fn fetch(&self, _: &StoreHash) -> Result<UpstreamResponse, SourceError> {
                panic!("expected a disk hit")
            }
        }
        let dir = TempCacheDir::new("perf46");
        let reads = Arc::new(Reads::default());
        let cache = NarinfoDiskCache::new(dir.path(), reads.clone(), reads.clone()).unwrap();
        cache.shared.install(
            VALID_KEY,
            &Entry {
                kind: EntryKind::Positive,
                fetched_at: 1000,
                body: GOOD.to_vec(),
            },
        );
        reads.hits.store(0, Ordering::Relaxed);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        rt.block_on(async {
            let key = StoreHash::new(VALID_KEY);
            let (release, blocked) = std::sync::mpsc::channel();
            let owner = tokio::task::spawn_blocking(move || blocked.recv().unwrap());
            for _ in 0..NarinfoDiskCache::MAX_DISK_READS {
                // Poll each lookup once and drop it while its read is queued,
                // exactly as when the caller's deadline expires.
                tokio::select! {
                    biased;
                    _ = cache.fetch(&key) => panic!("read skipped the busy pool"),
                    _ = cache.meta_for_token("1abc.nar.xz") => panic!("correlation skipped the busy pool"),
                    () = std::future::ready(()) => {}
                }
            }
            release.send(()).unwrap();
            owner.await.unwrap();
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            assert_eq!(cache.read_slots.available_permits(), NarinfoDiskCache::MAX_DISK_READS);
            assert_eq!(cache.fetch(&key).await.unwrap().status, 200);
            assert!(cache.meta_for_token("1abc.nar.xz").await.is_some());
        });
        assert_eq!(
            (
                reads.hits.load(Ordering::Relaxed),
                reads.correlations.load(Ordering::Relaxed)
            ),
            (1, 1),
            "only live lookups should touch disk"
        );
    }

    #[test]
    fn perf42_disk_miss_deducts_blocking_queue_time_before_forwarding() {
        #[derive(Default)]
        struct Recorder(Mutex<Vec<Option<Duration>>>);
        #[async_trait]
        impl NarinfoSource for Recorder {
            async fn fetch(&self, hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
                self.fetch_within(hash, None).await
            }
            async fn fetch_within(
                &self,
                _: &StoreHash,
                budget: Option<Duration>,
            ) -> Result<UpstreamResponse, SourceError> {
                self.0.lock().unwrap().push(budget);
                Err(SourceError::Upstream("recorded miss".into()))
            }
        }
        let dir = TempCacheDir::new("perf42");
        let source = std::sync::Arc::new(Recorder::default());
        let cache =
            NarinfoDiskCache::new(dir.path(), source.clone(), std::sync::Arc::new(SystemClock))
                .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let grant = Duration::from_millis(100);
        let queued = Duration::from_millis(40);
        rt.block_on(async {
            let key = StoreHash::new(VALID_KEY);
            for budget in [None, Some(grant), Some(queued / 2)] {
                let (release, blocked) = std::sync::mpsc::channel();
                let owner = tokio::task::spawn_blocking(move || blocked.recv().unwrap());
                let fetch = cache.fetch_within(&key, budget);
                tokio::pin!(fetch);
                // Poll once to queue the read behind the sole occupied worker.
                tokio::select! {
                    biased;
                    _ = &mut fetch => panic!("cache miss skipped the disk read"),
                    () = std::future::ready(()) => {}
                }
                tokio::time::advance(queued).await;
                // Drain the single-worker queue before yielding back to the
                // timer driver so paused time cannot advance to the deadline.
                let (done, drained) = std::sync::mpsc::channel();
                tokio::task::spawn_blocking(move || done.send(()).unwrap());
                release.send(()).unwrap();
                drained.recv_timeout(Duration::from_secs(5)).unwrap();
                owner.await.unwrap();
                assert!(fetch.await.is_err());
            }
        });
        assert_eq!(*source.0.lock().unwrap(), [None, Some(grant - queued)]);
    }

    #[test]
    fn queued_negative_cannot_return_after_a_holdings_gain() {
        let dir = TempCacheDir::new("queued-gain");
        let cache = cache_with_cap(dir.path(), 2);
        let rt = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let (release, blocked) = std::sync::mpsc::channel();
        let (ready, wait) = std::sync::mpsc::channel();
        rt.spawn_blocking(move || {
            ready.send(()).unwrap();
            blocked.recv().unwrap();
        });
        wait.recv().unwrap();
        let now = SystemClock.now_unix_secs();
        rt.block_on(async {
            cache.install_in_background(
                &StoreHash::new(VALID_KEY),
                Entry {
                    kind: EntryKind::Negative,
                    fetched_at: now,
                    body: Vec::new(),
                },
            );
        });
        cache.invalidate_negatives(|key| key == VALID_KEY);
        // A later answer commits in the same clock tick before the delayed writer.
        cache.shared.install(VALID_KEY, &positive(now));
        release.send(()).unwrap();
        drop(rt); // joins the delayed install even after pending was cleared
        assert_eq!(
            cache.shared.read_fresh(VALID_KEY).unwrap().kind,
            EntryKind::Positive
        );
        drop(cache);
        let reopened = cache_with_cap(dir.path(), 2);
        assert_eq!(
            reopened.shared.read_fresh(VALID_KEY).unwrap().kind,
            EntryKind::Positive
        );
    }

    /// The invalidation still finds the negatives after a RESTART: the sidecar's
    /// status column (index v3) carries the entry kind, so a restarted daemon does
    /// not need to re-decode every `.nic` to know which entries are negatives.
    #[tokio::test]
    async fn negatives_remain_invalidatable_after_a_restart() {
        let root = fresh_root("restart-gain");
        let hash = "0123456789abcdfghijklmnpqrsvwxyz";
        let source = std::sync::Arc::new(LaterGoodSource::new(&[hash]));
        let first =
            NarinfoDiskCache::new(&root, source.clone(), std::sync::Arc::new(SystemClock)).unwrap();
        assert_eq!(
            first.fetch(&StoreHash::new(hash)).await.unwrap().status,
            404
        );
        assert_eq!(source.asked(), 1);
        first.settled().await;
        drop(first);
        // Restart over the same directory (a new cache, warm from the sidecar).
        let restarted =
            NarinfoDiskCache::new(&root, source.clone(), std::sync::Arc::new(SystemClock)).unwrap();
        let dropped = restarted.invalidate_negatives(|h| h == hash);
        assert_eq!(
            dropped, 1,
            "the restarted cache must find the on-disk negative"
        );
        source.publish(hash);
        assert_eq!(
            restarted.fetch(&StoreHash::new(hash)).await.unwrap().status,
            200
        );
        assert_eq!(source.asked(), 2);
        restarted.settled().await;
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// `invalidate_all_negatives` (a Bloom full set's gain) drops ONLY negatives: a
    /// positive entry is the truth regardless of holdings and must stay a disk hit
    /// (no refetch), while a negative becomes a miss that asks the source again.
    #[tokio::test]
    async fn invalidate_all_negatives_leaves_positives_alone() {
        let root = fresh_root("gain-all");
        let positive = "0123456789abcdfghijklmnpqrsvwxyz";
        let negative = "zyxwvsrqpnmlkjihgfdcba9876543210";
        let source = std::sync::Arc::new(LaterGoodSource::new(&[negative]));
        let cache =
            NarinfoDiskCache::new(&root, source.clone(), std::sync::Arc::new(SystemClock)).unwrap();
        assert_eq!(
            cache.fetch(&StoreHash::new(positive)).await.unwrap().status,
            200
        );
        assert_eq!(
            cache.fetch(&StoreHash::new(negative)).await.unwrap().status,
            404
        );
        cache.settled().await;
        assert_eq!(source.asked(), 2);
        assert_eq!(cache.invalidate_all_negatives(), 1);
        assert_eq!(
            cache.fetch(&StoreHash::new(positive)).await.unwrap().status,
            200,
            "the positive stays cached"
        );
        assert_eq!(
            source.asked(),
            2,
            "a positive must NOT be dropped to a refetch"
        );
        assert_eq!(
            cache.fetch(&StoreHash::new(negative)).await.unwrap().status,
            404
        );
        assert_eq!(source.asked(), 3, "the negative was dropped and refetched");
        cache.settled().await;
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A cold narinfo is answered without waiting for its disk write (held up here by
    /// the bookkeeping lock the write needs), and a repeat before the write lands is a
    /// hit from memory, not a second upstream fetch.
    // Holding the bookkeeping write lock across the fetch is the point: it stalls the
    // disk write, and the response must not wait for it.
    #[allow(clippy::await_holding_lock, clippy::readonly_write_lock)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cold_narinfo_is_answered_before_its_disk_write() {
        let root =
            std::env::temp_dir().join(format!("nixp2p-nic-background-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cache = NarinfoDiskCache::new(
            &root,
            std::sync::Arc::new(GoodSource),
            std::sync::Arc::new(SystemClock),
        )
        .unwrap();
        let hash = StoreHash::new("0123456789abcdfghijklmnpqrsvwxyz");
        let held = cache.shared.book.write().unwrap();
        let answer = tokio::time::timeout(Duration::from_secs(2), cache.fetch(&hash)).await;
        let response = answer
            .expect("the response must not wait for the disk write")
            .unwrap();
        assert_eq!(response.status, 200);
        let again = tokio::time::timeout(Duration::from_secs(2), cache.fetch(&hash))
            .await
            .expect("a repeat must not wait either")
            .unwrap();
        assert_eq!(again.status, 200);
        drop(held);
        cache.settled().await;
        assert!(
            cache.shared.read_fresh(hash.as_str()).is_some(),
            "written once released"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- AC#2 bite: restart warms bookkeeping from the SIDECAR, not a .nic scan -

    /// The load path must warm `book` from the compact sidecar ALONE. Seed a fresh
    /// root with ONLY a sidecar (zero `.nic` bodies) and construct the cache: the
    /// two entries must appear in `book` even though there is nothing to scan. This
    /// is the biting oracle for AC#2 - a mutation that ignores the sidecar and
    /// always calls `rebuild_from_scan` would find ZERO `.nic` files, leave `book`
    /// empty, and redden every assertion below. (An integration test that keeps the
    /// `.nic` files cannot distinguish the two paths; this one can.)
    #[test]
    fn load_index_warms_book_from_sidecar_without_any_nic_file() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "nixp2p-nic-sidecar-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();

        // A positive entry (with a token) and a negative entry (empty token), and
        // NO `.nic` files at all. The status column is what lets a restart find the
        // negatives without re-decoding every `.nic`.
        let key_a = VALID_KEY;
        let key_b = "1a0lslqb6gbqnj6xqjlaljjqg6kgb3wz"; // distinct, still valid base32
        let sidecar = format!(
            "{INDEX_MAGIC}\n+\t{key_a}\t100\ttok-a.nar.xz\traw-a.nar\t200\n+\t{key_b}\t200\t\t\t404\n"
        );
        std::fs::write(root.join(INDEX_FILE), sidecar).unwrap();

        let cache = NarinfoDiskCache::with_max_entries(
            &root,
            std::sync::Arc::new(NoopSource),
            std::sync::Arc::new(SystemClock),
            NonZeroUsize::new(10).unwrap(),
        )
        .unwrap();

        {
            let book = cache.shared.book.read().unwrap();
            assert_eq!(
                book.records.len(),
                2,
                "both entries warmed from the sidecar with NO .nic present"
            );
            assert_eq!(book.lru.len(), 2, "lru mirrors records exactly");
            assert_eq!(
                book.token_index.get("tok-a.nar.xz").map(String::as_str),
                Some(key_a),
                "the positive entry's token->hash correlation was loaded from the sidecar"
            );
            assert_eq!(
                book.raw_token_index.get("raw-a.nar").map(String::as_str),
                Some(key_a),
                "the positive entry's raw_token->hash correlation was loaded from the sidecar"
            );
            assert!(
                !book.token_index.contains_key(""),
                "the negative entry's empty token is not indexed"
            );
            assert!(
                !book.raw_token_index.contains_key(""),
                "the negative entry's empty raw token is not indexed"
            );
            assert_eq!(
                book.negative_store_hashes(),
                vec![key_b.to_string()],
                "the sidecar's status column tells a restart which entry is negative"
            );
        }

        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A repeated install record for one `store_hash` (a re-install after expiry)
    /// replays as a replace, exactly like the live install: the later record wins
    /// and `lru` stays in step with `records` (no dangling BTreeSet tuple).
    #[test]
    fn read_sidecar_replays_a_repeated_install_as_a_replace() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "nixp2p-nic-dup-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        // Construct over an EMPTY dir first (construction would otherwise normalise
        // a corrupt sidecar by rescanning + rewriting it), then plant the duplicate
        // and read it directly.
        let cache = NarinfoDiskCache::with_max_entries(
            &root,
            std::sync::Arc::new(NoopSource),
            std::sync::Arc::new(SystemClock),
            NonZeroUsize::new(10).unwrap(),
        )
        .unwrap();
        let dup = format!(
            "{INDEX_MAGIC}\n+\t{VALID_KEY}\t100\ttok-old\traw-old.nar\t200\n+\t{VALID_KEY}\t200\t\t\t404\n"
        );
        std::fs::write(root.join(INDEX_FILE), dup).unwrap();
        let book = cache
            .shared
            .read_sidecar()
            .expect("a repeated install is valid");
        assert_eq!(book.records.len(), 1);
        assert_eq!(book.lru.len(), 1, "lru mirrors records exactly");
        assert_eq!(
            book.records[VALID_KEY].fetched_at, 200,
            "the later record wins"
        );
        assert!(
            book.token_index.is_empty(),
            "the replaced token is unlinked"
        );
        assert!(
            book.raw_token_index.is_empty(),
            "the replaced raw token is unlinked"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    // ---- the sidecar is an append-only log: O(1) per install, bounded, torn-tail safe -

    /// A distinct valid store hash per `i` (never equal to [`VALID_KEY`]).
    fn key_n(i: usize) -> String {
        let mut key = vec![b'z'; STORE_HASH_LEN];
        let mut v = i;
        for slot in key.iter_mut().take(8) {
            *slot = NIX_BASE32[v % 32];
            v /= 32;
        }
        String::from_utf8(key).unwrap()
    }

    fn cache_with_cap(root: &Path, cap: usize) -> NarinfoDiskCache {
        NarinfoDiskCache::with_max_entries(
            root,
            std::sync::Arc::new(NoopSource),
            std::sync::Arc::new(SystemClock),
            NonZeroUsize::new(cap).unwrap(),
        )
        .unwrap()
    }

    fn positive(fetched_at: u64) -> Entry {
        Entry {
            kind: EntryKind::Positive,
            fetched_at,
            body: GOOD.to_vec(),
        }
    }

    /// Warm `cache` with `n` live entries (no `.nic` bodies) and compact the log, as
    /// a restart over a large cache dir would leave it.
    fn prefill(cache: &NarinfoDiskCache, n: usize) {
        {
            let mut book = cache.shared.book.write().unwrap();
            for i in 0..n {
                book.insert(
                    &key_n(i),
                    1_000 + i as u64,
                    Some(format!("tok-{i}.nar.xz")),
                    Some(format!("raw-{i}.nar")),
                    EntryKind::Positive,
                );
            }
        }
        cache.shared.compact_index(true);
    }

    #[test]
    fn security_sec56_oversized_tokens_cannot_force_repeated_rebuilds() {
        let root = unique_tmp("oversized-correlation");
        let cache = cache_with_cap(&root, 4);
        cache.shared.install(VALID_KEY, &positive(1000));
        let oversized = "a".repeat(65536);
        for (i, field) in ["1abc.nar.xz", "1b2c3d"].iter().enumerate() {
            let mut entry = positive(1001 + i as u64);
            entry.body = std::str::from_utf8(GOOD)
                .unwrap()
                .replace(*field, &oversized)
                .replace("1b2c3d", "9abc")
                .replace("1abc.nar.xz", "9abc.nar.xz")
                .into_bytes();
            cache.shared.install(&key_n(i), &entry);
        }
        let longest = || {
            std::fs::read_to_string(root.join(INDEX_FILE))
                .unwrap()
                .split_inclusive('\n')
                .map(str::len)
                .max()
                .unwrap()
        };
        let written = longest();
        let readable = cache.shared.read_sidecar().is_some();
        drop(cache);
        let reopened = cache_with_cap(&root, 4);
        let compacted = longest();
        let classifier: crate::source::LanClassifier = std::sync::Arc::new(|_| true);
        let lookup = |token: &str| reopened.shared.meta_for_token(token, Some(&classifier));
        assert!(lookup("1b2c3d.nar").unwrap().lan_only);
        let retained =
            lookup(&oversized).is_some() || lookup(&format!("{oversized}.nar")).is_some();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(
            written.max(compacted) <= MAX_INDEX_RECORD_BYTES && readable && !retained,
            "written={written}, compacted={compacted}, replayable={readable}, oversized correlation retained={retained}"
        );
    }

    #[test]
    fn prop_security_sec56_correlation_fields_fit_replay_budget() {
        use proptest::prelude::*;
        let sizes = (1usize..400, 8usize..160, 1usize..1200);
        crate::prop_support::runner()
            .run(&sizes, |(url, hash, path)| {
                let info = format!(
                    "URL: nar/{}\nNarHash: sha256:{}\nNarSize: 1\nStorePath: {}\n",
                    "a".repeat(url),
                    "b".repeat(hash - 7),
                    "c".repeat(path)
                );
                let (token, raw) = entry_tokens(info.as_bytes());
                let expected = url <= 320 && hash <= 120 && path <= 1024;
                prop_assert_eq!(token.is_some(), expected);
                prop_assert_eq!(raw.is_some(), expected);
                let mut line = String::new();
                push_install_record(
                    &mut line,
                    VALID_KEY,
                    u64::MAX,
                    token.as_deref(),
                    raw.as_deref(),
                    200,
                );
                prop_assert!(line.len() <= MAX_INDEX_RECORD_BYTES);
                let log = format!("{INDEX_MAGIC}\n{line}");
                prop_assert!(replay_index(log.as_bytes()).is_some());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn security_sec56_replay_rejects_legacy_oversized_records() {
        // A single oversized line can fit within the total file budget.
        let mut log = format!("{INDEX_MAGIC}\n");
        push_install_record(&mut log, VALID_KEY, 1, Some(&"a".repeat(4096)), None, 200);
        assert!(replay_index(log.as_bytes()).is_none());
    }

    fn index_records(root: &Path) -> usize {
        std::fs::read_to_string(root.join(INDEX_FILE))
            .unwrap()
            .lines()
            .count()
            - 1
    }

    /// THE COST BITE: one more install into a cache already holding 20 000 entries
    /// writes O(1) bytes to the sidecar. RED on a full-index rewrite per install,
    /// which writes every live line (~1.5 MiB here).
    #[test]
    fn one_install_into_a_large_cache_writes_o1_index_bytes() {
        let root = unique_tmp("index-cost");
        let cache = cache_with_cap(&root, DEFAULT_MAX_ENTRIES);
        prefill(&cache, 20_000);
        let before = cache.shared.index_bytes_written.load(Ordering::Relaxed);
        cache.shared.install(VALID_KEY, &positive(50_000));
        let written = cache.shared.index_bytes_written.load(Ordering::Relaxed) - before;
        assert!(
            written > 0 && written < 1024,
            "one install must append O(1) index bytes, wrote {written}"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Install + eviction churn at a small cap keeps the log within twice the cap
    /// plus slack (compaction runs), and the log still replays to the live set.
    /// RED without compaction: the log grows by two records per install.
    #[test]
    fn index_log_stays_bounded_under_install_and_eviction_churn() {
        let root = unique_tmp("index-bound");
        let cap = 4;
        let cache = cache_with_cap(&root, cap);
        for i in 0..1_000 {
            cache.shared.install(&key_n(i), &positive(1_000 + i as u64));
            let records = index_records(&root);
            assert!(
                records <= 2 * cap + INDEX_COMPACT_SLACK,
                "after install {i} the log holds {records} records"
            );
        }
        let replayed = cache.shared.read_sidecar().expect("the log replays");
        let book = cache.shared.book.read().unwrap();
        assert_eq!(replayed.lru, book.lru, "the log replays to the live set");
        assert_eq!(replayed.token_index, book.token_index);
        assert_eq!(replayed.raw_token_index, book.raw_token_index);
        drop(book);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn truncated_index_cannot_evict_under_cap_replacements_on_restart() {
        let dir = TempCacheDir::new("index-truncated-over-cap");
        let cache = cache_with_cap(dir.path(), 2);
        let (a, b, c) = (key_n(0), key_n(1), key_n(2));
        cache.shared.install(&a, &positive(1));
        cache.shared.install(&b, &positive(2));
        cache.shared.install(&c, &positive(3));
        let index = dir.path().join(INDEX_FILE);
        let log = std::fs::read_to_string(&index).unwrap();
        let (prefix, _) = log.split_once(&format!("-\t{a}\n")).unwrap();
        // A is installed again, replacing B. Only the original three install
        // records survive on disk, so the oldest index row now names fresh A.
        cache.shared.install(&a, &positive(4));
        drop(cache);
        std::fs::write(&index, prefix).unwrap();
        let restarted = cache_with_cap(dir.path(), 2);
        let book = restarted.shared.book.read().unwrap();
        assert_eq!(book.records.len(), 2);
        for key in [a, c] {
            assert!(book.records.contains_key(&key));
            assert!(dir.path().join(format!("{key}.nic")).exists());
        }
    }

    /// A crash mid-append leaves a final line without its newline: it is ignored and
    /// everything before it (installs AND removals) loads; the restart compaction
    /// then drops the torn tail so later appends start on a clean line.
    #[test]
    fn load_ignores_a_torn_final_record() {
        let root = unique_tmp("index-torn");
        std::fs::create_dir_all(&root).unwrap();
        let (a, b, c) = (key_n(1), key_n(2), key_n(3));
        let log = format!(
            "{INDEX_MAGIC}\n+\t{a}\t100\ttok-a\traw-a.nar\t200\n+\t{b}\t200\ttok-b\traw-b.nar\t200\n-\t{a}\n+\t{c}\t30"
        );
        std::fs::write(root.join(INDEX_FILE), log).unwrap();
        let cache = cache_with_cap(&root, 10);
        {
            let book = cache.shared.book.read().unwrap();
            let live: Vec<&str> = book.lru.iter().map(|(_, h)| h.as_str()).collect();
            assert_eq!(live, [b.as_str()], "a removed, c torn, b loaded");
            assert_eq!(book.token_index.get("tok-b"), Some(&b));
            assert_eq!(book.raw_token_index.get("raw-b.nar"), Some(&b));
        }
        let compacted = std::fs::read_to_string(root.join(INDEX_FILE)).unwrap();
        assert_eq!(
            compacted,
            format!("{INDEX_MAGIC}\n+\t{b}\t200\ttok-b\traw-b.nar\t200\n")
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Any malformed COMPLETE line, or the old one-line-per-entry format, rejects
    /// the whole log, so the load falls back to the `.nic` rescan.
    #[test]
    fn replay_rejects_a_malformed_line_and_the_v1_format() {
        let a = key_n(1);
        for bad in [
            format!("{INDEX_MAGIC}\n+\t{a}\tnot-a-number\t\t\t200\n"),
            format!("{INDEX_MAGIC}\n+\t{a}\t100\n"),
            format!("{INDEX_MAGIC}\n+\t{a}\t100\ttok\n"),
            // Pre-v4 (raw_token-less) install line under v4 magic: rejected.
            format!("{INDEX_MAGIC}\n+\t{a}\t100\ttok\t200\n"),
            format!("{INDEX_MAGIC}\n+\t{a}\t100\ttok\traw.nar\t999\n"),
            format!("{INDEX_MAGIC}\n-\t../etc\n"),
            format!("{INDEX_MAGIC}\n*\t{a}\n"),
            format!("{INDEX_MAGIC}\n\n"),
            format!("NIXP2P-NARINFO-INDEX\t1\n{a}\t100\t\n"),
            format!("NIXP2P-NARINFO-INDEX\t2\n+\t{a}\t100\ttok\n"),
            format!("NIXP2P-NARINFO-INDEX\t3\n+\t{a}\t100\ttok\t200\n"),
        ] {
            assert!(
                replay_index(bad.as_bytes()).is_none(),
                "must reject {bad:?}"
            );
        }
        let good = format!("{INDEX_MAGIC}\n+\t{a}\t100\ttok\twith-tab\traw.nar\t404\n");
        let book = replay_index(good.as_bytes()).expect("a tab inside the token is fine");
        assert_eq!(book.records[&a].token.as_deref(), Some("tok\twith-tab"));
        assert_eq!(book.records[&a].raw_token.as_deref(), Some("raw.nar"));
        assert_eq!(book.records[&a].kind, EntryKind::Negative);
    }

    /// Before/after number for the per-install index cost. Run with
    /// `cargo test -p daemon-core --release --lib bench_1000_installs -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark, run by hand"]
    fn bench_1000_installs_into_a_50k_entry_cache() {
        let root = unique_tmp("index-bench");
        let cache = cache_with_cap(&root, DEFAULT_MAX_ENTRIES);
        prefill(&cache, 50_000);
        let started = std::time::Instant::now();
        for i in 0..1_000 {
            cache
                .shared
                .install(&key_n(50_000 + i), &positive(100_000 + i as u64));
        }
        eprintln!(
            "1000 installs into a 50000-entry cache: {} ms",
            started.elapsed().as_millis()
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    // ---- AC#1 bite: cache disk I/O runs OFF the Tokio worker ------------------

    /// A `Clock` whose `now_unix_secs()` blocks for `sleep` once `armed`, standing
    /// in for a slow disk/fsync. It returns a CONSTANT time (so TTL freshness is
    /// unaffected - the entry never expires); only the WALL-CLOCK cost is injected.
    /// `read_fresh` calls the clock AFTER decoding the entry, so the block lands
    /// exactly inside the region TASK-28 moves onto `spawn_blocking`.
    struct ArmableSlowClock {
        armed: std::sync::atomic::AtomicBool,
        sleep: Duration,
    }
    impl Clock for ArmableSlowClock {
        fn now_unix_secs(&self) -> u64 {
            if self.armed.load(Ordering::Relaxed) {
                std::thread::sleep(self.sleep);
            }
            1000
        }
    }

    /// THE AC#1 BITE. On a SINGLE-worker (`current_thread`) runtime the cache
    /// serves a disk HIT whose read deliberately blocks for 800 ms (the armed
    /// clock stands in for a slow fsync/disk). A concurrent 50 ms task is started
    /// alongside it. If the blocking read runs OFF the worker (`spawn_blocking`,
    /// TASK-28) the lone worker stays free to poll the 50 ms task, which finishes
    /// FIRST. If the read runs ON the worker (the pre-TASK-28 code, or a mutation
    /// that reverts the `spawn_blocking`) the single thread is stuck in
    /// `thread::sleep(800ms)` and the 50 ms task cannot even start until the fetch
    /// returns - so the fetch records FIRST and the assertion goes RED.
    ///
    /// MUTATION-PROOF: replace the `disk_read(move |shared| shared.read_fresh(&key))`
    /// in `fetch_within` with a direct `self.shared.read_fresh(store_hash.as_str())`
    /// and this test reddens (order becomes `["A", "B"]`).
    #[test]
    fn ac1_cache_read_runs_off_the_tokio_worker() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "nixp2p-nic-offworker-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();

        let clock = std::sync::Arc::new(ArmableSlowClock {
            armed: std::sync::atomic::AtomicBool::new(false),
            sleep: Duration::from_millis(800),
        });
        let cache = std::sync::Arc::new(
            NarinfoDiskCache::with_max_entries(
                &root,
                std::sync::Arc::new(NoopSource), // never consulted on a HIT
                clock.clone(),
                NonZeroUsize::new(10).unwrap(),
            )
            .unwrap(),
        );

        // Populate one valid, fresh entry directly (sync install; the clock is not
        // armed yet, so this is fast). A later fetch of this key is a disk HIT.
        cache.shared.install(
            VALID_KEY,
            &Entry {
                kind: EntryKind::Positive,
                fetched_at: 1000,
                body: GOOD.to_vec(),
            },
        );
        assert!(
            root.join(format!("{VALID_KEY}.nic")).exists(),
            "entry must be on disk so the fetch is a HIT (read_fresh reaches the clock)"
        );

        // Arm the clock so the HIT's `read_fresh` blocks 800 ms inside its read.
        clock.armed.store(true, Ordering::Relaxed);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let order: std::sync::Arc<std::sync::Mutex<Vec<&'static str>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));

        rt.block_on(async {
            let a_cache = cache.clone();
            let a_order = order.clone();
            let a = tokio::spawn(async move {
                let _ = a_cache.fetch(&StoreHash::new(VALID_KEY)).await;
                a_order.lock().unwrap().push("A"); // the slow blocking fetch
            });
            // Let A be polled once so it dispatches its blocking read to the
            // blocking pool and yields (returns Pending) before B starts timing.
            tokio::task::yield_now().await;
            // B: a fast concurrent task. Off-worker -> ~50 ms; on-worker it cannot
            // run until A's 800 ms fetch completes.
            tokio::time::sleep(Duration::from_millis(50)).await;
            order.lock().unwrap().push("B");
            a.await.unwrap();
        });

        let seq = order.lock().unwrap().clone();
        assert_eq!(
            seq.first().copied(),
            Some("B"),
            "the cache read + its blocking clock/fsync must run OFF the worker: a \
             concurrent 50ms task must finish before the 800ms-blocked fetch. Got \
             {seq:?} (\"A\" first == the blocking read starved the worker)"
        );

        std::fs::remove_dir_all(&root).unwrap();
    }

    // ---- Stateful / sequence property tests (honour PROPTEST_CASES) ---------

    struct TempCacheDir(PathBuf);

    impl TempCacheDir {
        fn new(tag: &str) -> Self {
            Self(fresh_root(tag))
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempCacheDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct StepClock(AtomicU64);

    impl StepClock {
        fn new(start: u64) -> Self {
            Self(AtomicU64::new(start))
        }
        fn tick(&self) -> u64 {
            self.0.fetch_add(1, Ordering::Relaxed) + 1
        }
    }

    impl Clock for StepClock {
        fn now_unix_secs(&self) -> u64 {
            self.0.load(Ordering::Relaxed)
        }
    }

    struct ScriptedNarinfoSource {
        responses: Mutex<HashMap<String, Option<Vec<u8>>>>,
        asks: AtomicU64,
    }

    impl ScriptedNarinfoSource {
        fn new() -> Self {
            Self {
                responses: Mutex::new(HashMap::new()),
                asks: AtomicU64::new(0),
            }
        }
        fn set(&self, hash: &str, body: Option<Vec<u8>>) {
            self.responses
                .lock()
                .unwrap()
                .insert(hash.to_string(), body);
        }
        fn asks(&self) -> u64 {
            self.asks.load(Ordering::Relaxed)
        }
    }

    #[async_trait]
    impl NarinfoSource for ScriptedNarinfoSource {
        async fn fetch(&self, hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
            self.asks.fetch_add(1, Ordering::Relaxed);
            let answer = self
                .responses
                .lock()
                .unwrap()
                .get(hash.as_str())
                .cloned()
                .flatten();
            match answer {
                Some(body) => Ok(UpstreamResponse {
                    status: 200,
                    headers: http::HeaderMap::new(),
                    body: crate::body::full(bytes::Bytes::from(body)),
                    source: None,
                }),
                None => Ok(UpstreamResponse {
                    status: 404,
                    headers: http::HeaderMap::new(),
                    body: crate::body::empty(),
                    source: None,
                }),
            }
        }
    }

    #[tokio::test]
    async fn perf58_recheck_authority_without_republishing_unchanged_correlation() {
        use std::sync::Arc;
        struct Authority(ScriptedNarinfoSource);
        #[async_trait]
        impl NarinfoSource for Authority {
            fn requires_fresh_authority(&self) -> bool {
                true
            }
            async fn fetch(&self, hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
                self.0.fetch(hash).await
            }
        }
        let dir = TempCacheDir::new("perf58");
        let origin = Arc::new(Authority(ScriptedNarinfoSource::new()));
        let clock = Arc::new(StepClock::new(100));
        let cache = NarinfoDiskCache::new(dir.path(), origin.clone(), clock.clone()).unwrap();
        let hash = StoreHash::new(VALID_KEY);
        let path = cache.shared.entry_path(VALID_KEY).unwrap();
        let written = || cache.shared.index_bytes_written.load(Ordering::Relaxed);
        for (i, rev) in [1, 1, 2, 2].into_iter().enumerate() {
            if i == 3 {
                std::fs::remove_file(&path).unwrap();
            }
            let before = written();
            let body = narinfo_body_for(VALID_KEY, rev);
            origin.0.set(VALID_KEY, Some(body.clone()));
            clock.tick();
            let answer = cache.fetch(&hash).await.unwrap();
            assert_eq!(answer.body.collect().await.unwrap().to_bytes(), body);
            cache.settled().await;
            assert_eq!(origin.0.asks(), i as u64 + 1);
            assert_eq!(cache.shared.read_fresh(VALID_KEY).unwrap().body, body);
            assert_eq!(written() > before, i != 1, "unexpected write at step {i}");
        }
    }

    fn narinfo_body_for(hash: &str, rev: u64) -> Vec<u8> {
        format!(
            "StorePath: /nix/store/{hash}-pkg-{rev}\n\
URL: nar/{hash}-{rev}.nar.xz\n\
Compression: xz\n\
FileHash: sha256:0000{rev:04x}\n\
FileSize: {}\n\
NarHash: sha256:1b2c3d{rev:04x}\n\
NarSize: {}\n\
References: \n\
Sig: k:AAAA{rev}==\n",
            100 + rev,
            4096 + rev
        )
        .into_bytes()
    }

    #[derive(Debug, Clone)]
    enum SidecarFault {
        Clean,
        Missing,
        TruncatePercent(u8),
        CorruptBytes(Vec<u8>),
    }

    #[derive(Debug, Clone)]
    enum CacheOp {
        InstallPositive(usize),
        InstallNegative(usize),
        Lookup(usize),
        InvalidateNegative(usize),
        InvalidateAllNegatives,
        Restart(SidecarFault),
        PlantOversized(usize, u64),
    }

    fn cache_op_strategy() -> impl proptest::strategy::Strategy<Value = CacheOp> {
        use proptest::prelude::*;
        let fault = prop_oneof![
            2 => Just(SidecarFault::Clean),
            2 => Just(SidecarFault::Missing),
            3 => (0u8..=100).prop_map(SidecarFault::TruncatePercent),
            3 => prop::collection::vec(any::<u8>(), 0..64).prop_map(SidecarFault::CorruptBytes),
        ];
        prop_oneof![
            4 => (0usize..6).prop_map(CacheOp::InstallPositive),
            4 => (0usize..6).prop_map(CacheOp::InstallNegative),
            3 => (0usize..6).prop_map(CacheOp::Lookup),
            3 => (0usize..6).prop_map(CacheOp::InvalidateNegative),
            1 => Just(CacheOp::InvalidateAllNegatives),
            3 => fault.prop_map(CacheOp::Restart),
            2 => (0usize..6, 1u64..=10_000_000).prop_map(|(i, extra)| CacheOp::PlantOversized(i, extra)),
        ]
    }

    #[test]
    fn prop_read_bounded_enforces_exact_bound_and_skips_oversized() {
        use proptest::prelude::*;
        let strategy = (
            0usize..=2048,
            prop::collection::vec(any::<u8>(), 0..=2500),
            1u64..=100_000_000,
        );
        crate::prop_support::runner()
            .run(&strategy, |(bound, payload, sparse_extra)| {
                let dir = TempCacheDir::new("prop-bounded");
                std::fs::create_dir_all(dir.path()).unwrap();

                let exact = dir.path().join("exact.nic");
                std::fs::write(&exact, &payload).unwrap();
                let got = read_bounded(&exact, bound).unwrap();
                if payload.len() <= bound {
                    prop_assert_eq!(got, Some(payload));
                } else {
                    prop_assert_eq!(got, None);
                }

                // A sparse file past MAX_ENTRY_FILE_BYTES is rejected by metadata length
                // before any byte is read into memory.
                let huge = dir.path().join("huge.nic");
                let file = std::fs::File::create(&huge).unwrap();
                file.set_len(MAX_ENTRY_FILE_BYTES as u64 + sparse_extra)
                    .unwrap();
                drop(file);
                prop_assert_eq!(read_bounded(&huge, MAX_ENTRY_FILE_BYTES).unwrap(), None);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn prop_narinfo_cache_stateful_sequences_and_restart() {
        use proptest::prelude::*;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let strategy = (
            2usize..=6,
            prop::collection::vec(cache_op_strategy(), 1..=25),
        );
        crate::prop_support::runner()
            .run(&strategy, |(cap, ops)| {
                let dir = TempCacheDir::new("prop-stateful");
                let keys: Vec<String> = (0..6).map(key_n).collect();
                let source = std::sync::Arc::new(ScriptedNarinfoSource::new());
                let clock = std::sync::Arc::new(StepClock::new(10_000));
                let mut cache = NarinfoDiskCache::with_max_entries(
                    dir.path(),
                    source.clone(),
                    clock.clone(),
                    NonZeroUsize::new(cap).unwrap(),
                )
                .unwrap();

                // Track live positive bodies on disk and hashes whose negative was
                // explicitly invalidated (and not yet re-cached as 404).
                let mut live_positives: HashMap<String, Vec<u8>> = HashMap::new();
                let mut invalidated_negatives: BTreeSet<String> = BTreeSet::new();
                let mut live_negatives: BTreeSet<String> = BTreeSet::new();
                let mut rev = 1u64;

                rt.block_on(async {
                    for op in ops {
                        match op {
                            CacheOp::InstallPositive(idx) => {
                                let hash = &keys[idx];
                                clock.tick();
                                rev += 1;
                                let body = narinfo_body_for(hash, rev);
                                source.set(hash, Some(body.clone()));
                                let before_asks = source.asks();
                                let resp = cache.fetch(&StoreHash::new(hash)).await.unwrap();
                                cache.settled().await;
                                let asked = source.asks() > before_asks;
                                if let Some(expected_body) = live_positives.get(hash) {
                                    // Already cached positive: must serve verbatim from disk without asking upstream.
                                    prop_assert!(!asked, "cached positive must not re-ask upstream");
                                    prop_assert_eq!(resp.status, 200);
                                    prop_assert_eq!(&body_bytes(resp).await, expected_body);
                                } else if !asked {
                                    // Served from a cached negative; must NOT be an invalidated negative.
                                    prop_assert!(!invalidated_negatives.contains(hash));
                                    prop_assert_eq!(resp.status, 404);
                                } else {
                                    prop_assert_eq!(resp.status, 200);
                                    prop_assert_eq!(body_bytes(resp).await, body.clone());
                                    live_positives.insert(hash.clone(), body);
                                    live_negatives.remove(hash);
                                    invalidated_negatives.remove(hash);
                                }
                            }
                            CacheOp::InstallNegative(idx) => {
                                let hash = &keys[idx];
                                clock.tick();
                                source.set(hash, None);
                                let before_asks = source.asks();
                                let resp = cache.fetch(&StoreHash::new(hash)).await.unwrap();
                                cache.settled().await;
                                let asked = source.asks() > before_asks;
                                if let Some(expected_body) = live_positives.get(hash) {
                                    prop_assert!(!asked);
                                    prop_assert_eq!(resp.status, 200);
                                    prop_assert_eq!(&body_bytes(resp).await, expected_body);
                                } else {
                                    prop_assert_eq!(resp.status, 404);
                                    if asked {
                                        live_negatives.insert(hash.clone());
                                        invalidated_negatives.remove(hash);
                                    } else {
                                        prop_assert!(!invalidated_negatives.contains(hash));
                                    }
                                }
                            }
                            CacheOp::Lookup(idx) => {
                                let hash = &keys[idx];
                                rev += 1;
                                let fresh = narinfo_body_for(hash, rev);
                                source.set(hash, Some(fresh.clone()));
                                let before_asks = source.asks();
                                let resp = cache.fetch(&StoreHash::new(hash)).await.unwrap();
                                cache.settled().await;
                                let asked = source.asks() > before_asks;
                                if invalidated_negatives.contains(hash) {
                                    // An invalidated negative must NEVER be served as a cached 404.
                                    prop_assert!(
                                        asked,
                                        "invalidated negative must consult upstream, never serve cached 404"
                                    );
                                    prop_assert_eq!(resp.status, 200);
                                    prop_assert_eq!(body_bytes(resp).await, fresh.clone());
                                    live_positives.insert(hash.clone(), fresh);
                                    invalidated_negatives.remove(hash);
                                } else if let Some(expected_body) = live_positives.get(hash) {
                                    prop_assert!(!asked);
                                    prop_assert_eq!(resp.status, 200);
                                    prop_assert_eq!(&body_bytes(resp).await, expected_body);
                                } else if asked {
                                    prop_assert_eq!(resp.status, 200);
                                    prop_assert_eq!(body_bytes(resp).await, fresh.clone());
                                    live_positives.insert(hash.clone(), fresh);
                                    live_negatives.remove(hash);
                                } else {
                                    prop_assert_eq!(resp.status, 404);
                                }
                            }
                            CacheOp::InvalidateNegative(idx) => {
                                let hash = &keys[idx];
                                let dropped = cache.invalidate_negatives(|h| h == hash);
                                if live_positives.contains_key(hash) {
                                    prop_assert_eq!(
                                        dropped,
                                        0,
                                        "invalidate_negatives must never drop a positive entry"
                                    );
                                }
                                if dropped > 0 {
                                    live_negatives.remove(hash);
                                    invalidated_negatives.insert(hash.clone());
                                    // Verify immediately on disk: the negative file is gone.
                                    let entry_path = dir.path().join(format!("{hash}.nic"));
                                    prop_assert!(!entry_path.exists());
                                }
                            }
                            CacheOp::InvalidateAllNegatives => {
                                let dropped = cache.invalidate_all_negatives();
                                if dropped > 0 {
                                    for hash in std::mem::take(&mut live_negatives) {
                                        if !dir.path().join(format!("{hash}.nic")).exists() {
                                            invalidated_negatives.insert(hash);
                                        }
                                    }
                                }
                                // Every live positive on disk must remain untouched.
                                for hash in live_positives.keys() {
                                    prop_assert!(
                                        dir.path().join(format!("{hash}.nic")).exists(),
                                        "invalidate_all_negatives must not delete positives"
                                    );
                                }
                            }
                            CacheOp::PlantOversized(idx, extra) => {
                                let hash = &keys[idx];
                                let entry_path = dir.path().join(format!("{hash}.nic"));
                                let file = std::fs::File::create(&entry_path).unwrap();
                                file.set_len(MAX_ENTRY_FILE_BYTES as u64 + extra).unwrap();
                                drop(file);
                                live_positives.remove(hash);
                                live_negatives.remove(hash);
                                // Bounded disk read must reject the oversized file and refetch.
                                rev += 1;
                                let fresh = narinfo_body_for(hash, rev);
                                source.set(hash, Some(fresh.clone()));
                                let before_asks = source.asks();
                                let resp = cache.fetch(&StoreHash::new(hash)).await.unwrap();
                                cache.settled().await;
                                prop_assert!(
                                    source.asks() > before_asks,
                                    "oversized entry file must miss to upstream, never be served"
                                );
                                prop_assert_eq!(resp.status, 200);
                                prop_assert_eq!(body_bytes(resp).await, fresh.clone());
                                let new_size = std::fs::metadata(&entry_path).unwrap().len() as usize;
                                prop_assert!(new_size <= MAX_ENTRY_FILE_BYTES);
                                live_positives.insert(hash.clone(), fresh);
                                invalidated_negatives.remove(hash);
                            }
                            CacheOp::Restart(fault) => {
                                cache.settled().await;
                                // Snapshot which positives are actually on disk right before restart.
                                let on_disk_before: Vec<(String, Vec<u8>)> = live_positives
                                    .iter()
                                    .filter(|(h, _)| dir.path().join(format!("{h}.nic")).exists())
                                    .map(|(h, b)| (h.clone(), b.clone()))
                                    .collect();
                                let total_nic_before = std::fs::read_dir(dir.path())
                                    .unwrap()
                                    .flatten()
                                    .filter(|e| e.path().extension().is_some_and(|x| x == "nic"))
                                    .count();
                                drop(cache);

                                let index_path = dir.path().join(INDEX_FILE);
                                match fault {
                                    SidecarFault::Clean => {}
                                    SidecarFault::Missing => {
                                        let _ = std::fs::remove_file(&index_path);
                                    }
                                    SidecarFault::TruncatePercent(pct) => {
                                        if let Ok(bytes) = std::fs::read(&index_path) {
                                            let cut = bytes.len() * usize::from(pct) / 100;
                                            std::fs::write(&index_path, &bytes[..cut]).unwrap();
                                        }
                                    }
                                    SidecarFault::CorruptBytes(garbage) => {
                                        std::fs::write(&index_path, garbage).unwrap();
                                    }
                                }

                                cache = NarinfoDiskCache::with_max_entries(
                                    dir.path(),
                                    source.clone(),
                                    clock.clone(),
                                    NonZeroUsize::new(cap).unwrap(),
                                )
                                .unwrap();

                                // Reconcile live_positives if trim_to_cap evicted an over-cap orphan,
                                // while strictly asserting that when total entries <= cap, EVERY
                                // valid positive entry survives restart verbatim with 0 upstream asks.
                                for (hash, expected_body) in on_disk_before {
                                    let still_on_disk =
                                        dir.path().join(format!("{hash}.nic")).exists();
                                    if total_nic_before <= cap {
                                        prop_assert!(
                                            still_on_disk,
                                            "valid positive {hash} under cap must survive restart"
                                        );
                                    }
                                    if still_on_disk {
                                        let before_asks = source.asks();
                                        let resp =
                                            cache.fetch(&StoreHash::new(&hash)).await.unwrap();
                                        prop_assert_eq!(
                                            source.asks(),
                                            before_asks,
                                            "positive entry surviving restart must hit disk"
                                        );
                                        prop_assert_eq!(resp.status, 200);
                                        prop_assert_eq!(body_bytes(resp).await, expected_body);
                                    } else {
                                        live_positives.remove(&hash);
                                    }
                                }

                                // No invalidated negative may resurrect as a cached 404 after restart.
                                for hash in &invalidated_negatives {
                                    prop_assert!(
                                        cache.shared.read_fresh(hash).is_none(),
                                        "invalidated negative {hash} must not resurrect after restart"
                                    );
                                }
                            }
                        }

                        // Sync our positive/negative tracking with eviction when over cap.
                        live_positives.retain(|h, _| dir.path().join(format!("{h}.nic")).exists());
                        live_negatives.retain(|h| dir.path().join(format!("{h}.nic")).exists());
                    }
                    Ok(())
                })
            })
            .unwrap();
    }
}
