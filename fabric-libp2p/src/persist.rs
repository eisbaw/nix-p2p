//! On-disk DURABLE FLOOR persistence (TASK-176 #1) for the directory's anti-rollback
//! floor and the announcer's per-key announce sequence.
//!
//! The frozen `record_store` module doc names DURABLE SEQUENCE as the BACKEND's
//! obligation: a consumer that restarts and loses its floor can be served a still-valid
//! rolled-back record until it re-observes the newer sequence; a provider that restarts
//! and loses its counter mints a withdrawal at sequence 1 that silently loses. This
//! module is that durability, kept the project's "git-not-db" way: a small, GREPPABLE,
//! line-oriented TEXT file (one slot per line, lowercase hex), atomically replaced
//! (write-temp + rename) so a crash mid-write never leaves a torn file.
//!
//! The floor is an OPTIMISATION/SECURITY cache, not authoritative state: a corrupt or
//! unreadable LINE costs the anti-rollback guarantee for THAT slot (it degrades to
//! session-fresh, exactly as a restart without persistence would), so a bad line is
//! logged loudly and SKIPPED rather than aborting the load - one poisoned line must not
//! deny a node its whole floor. A wholly unreadable FILE is different: that loses the
//! ENTIRE floor, so [`load_floors`] FAILS (distinguishing first creation - file absent -
//! from a read failure) and the durable caller ([`crate::floor_store::FloorStore`])
//! fail-closes rather than silently restarting from an empty floor.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use peer_fabric::{
    ContentKey, NodeId, ProviderAssertion, SlotFloor, decode_provider_assertion,
    encode_provider_record,
};

/// Advisory lock filename held inside a durable `state_dir` for the lifetime of a running node.
pub const STATE_LOCK_FILENAME: &str = ".state.lock";

/// Exclusive advisory lock on `<state_dir>/.state.lock` held for the lifetime of a durable node.
/// Dropping the guard closes the file descriptor and releases the OS lock.
pub struct StateDirLock {
    _file: fs::File,
}

impl StateDirLock {
    /// Ensure `state_dir` exists and acquire a non-blocking exclusive advisory lock on
    /// `<state_dir>/.state.lock`. Fails loud if another live node already holds it.
    pub fn acquire(state_dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(state_dir)
            .map_err(|e| format!("creating durable state dir {}: {e}", state_dir.display()))?;
        let lock_path = state_dir.join(STATE_LOCK_FILENAME);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| format!("opening state_dir lock {}: {e}", lock_path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(StateDirLock { _file: file }),
            Err(fs::TryLockError::WouldBlock) => Err(format!(
                "durable state_dir {} is already locked by another running node ({}); \
                 two nodes must not share one state_dir",
                state_dir.display(),
                lock_path.display()
            )),
            Err(fs::TryLockError::Error(e)) => Err(format!(
                "acquiring advisory lock on {}: {e}",
                lock_path.display()
            )),
        }
    }
}

/// Schema header lines every durable state file opens with.
const FLOOR_HEADER: &str = "# nix-p2p fabric-libp2p directory-floor v1";
const SEQ_HEADER: &str = "# nix-p2p fabric-libp2p announce-seq v1";
const STATE_INIT_HEADER: &str = "# nix-p2p fabric-libp2p state-initialized v1";

/// Classification of a durable `state_dir` under the atomic initialization trichotomy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateDirInit {
    /// None of the required durable files exist: genuine first boot.
    Fresh,
    /// All required durable files exist: initialized state dir ready to validate and load.
    Initialized,
}

/// Enforce the durable `state_dir` initialization trichotomy over `required`:
///   (a) all required files exist -> `Ok(StateDirInit::Initialized)`;
///   (b) none of the required files exist -> `Ok(StateDirInit::Fresh)`;
///   (c) any partial subset -> `Err(...)` naming the present and missing files (fail-closed).
pub fn check_state_dir_trichotomy(
    dir: &Path,
    required: &[&'static str],
) -> Result<StateDirInit, String> {
    let mut present = Vec::new();
    let mut missing = Vec::new();
    for &name in required {
        if dir.join(name).exists() {
            present.push(name);
        } else {
            missing.push(name);
        }
    }
    if present.is_empty() {
        Ok(StateDirInit::Fresh)
    } else if missing.is_empty() {
        Ok(StateDirInit::Initialized)
    } else {
        Err(format!(
            "libp2p state dir {} is INCONSISTENT: present={present:?}, missing={missing:?}. \
             Partial state loss can silently rekey this node or roll back its monotonic \
             anti-rollback/sequence floors. Refusing to start: restore the missing file(s), \
             or wipe the state dir to start fresh.",
            dir.display()
        ))
    }
}

/// Eagerly write valid empty `announce-seq-v1.txt` and `provider-floor-v1.txt` sidecars at
/// first boot so subsequent boots can distinguish genuine first boot from partial deletion.
pub fn init_empty_floor_sidecars(dir: &Path) -> Result<(), String> {
    save_seqs_checked(&dir.join(crate::ANNOUNCE_SEQ_FILENAME), &[]).map_err(|e| {
        format!(
            "initializing durable sequence file in {}: {e}",
            dir.display()
        )
    })?;
    save_floors(&dir.join(crate::PROVIDER_FLOOR_FILENAME), &[]).map_err(|e| {
        format!(
            "initializing durable provider-floor file in {}: {e}",
            dir.display()
        )
    })?;
    Ok(())
}

/// Atomically write the eager `state-initialized-v1` commit marker last during first boot,
/// fsyncing the marker, `dir`, and `dir`'s parent directory so first-time directory creation
/// is durable across power loss.
pub fn write_state_initialized_marker(dir: &Path) -> Result<(), String> {
    let marker_path = dir.join(crate::STATE_INITIALIZED_FILENAME);
    let mut text = String::from(STATE_INIT_HEADER);
    text.push('\n');
    write_atomic(&marker_path, &text).map_err(|e| {
        format!(
            "writing durable state-initialized marker {}: {e}",
            marker_path.display()
        )
    })?;
    if let Some(parent) = dir.parent()
        && !parent.as_os_str().is_empty()
    {
        fsync_dir(parent).map_err(|e| {
            format!(
                "fsyncing parent of durable state dir {}: {e}",
                parent.display()
            )
        })?;
    }
    Ok(())
}

/// Verify that `state-initialized-v1` exists, is readable, and carries the expected header.
pub fn validate_state_initialized_marker(dir: &Path) -> Result<(), String> {
    let marker_path = dir.join(crate::STATE_INITIALIZED_FILENAME);
    let text = fs::read_to_string(&marker_path).map_err(|e| {
        format!(
            "reading durable state-initialized marker {}: {e}",
            marker_path.display()
        )
    })?;
    match text.lines().next() {
        Some(STATE_INIT_HEADER) => Ok(()),
        other => Err(format!(
            "durable state-initialized marker {} is malformed (header={other:?})",
            marker_path.display()
        )),
    }
}

/// Verify that both durable floor/sequence sidecars are readable and carry valid headers.
pub fn validate_floor_sidecar_headers(dir: &Path) -> Result<(), String> {
    let seq_path = dir.join(crate::ANNOUNCE_SEQ_FILENAME);
    let seq_text = fs::read_to_string(&seq_path).map_err(|e| {
        format!(
            "reading durable announce-seq file {}: {e}",
            seq_path.display()
        )
    })?;
    if seq_text.lines().next() != Some(SEQ_HEADER) {
        return Err(format!(
            "durable announce-seq file {} has an invalid or corrupt header",
            seq_path.display()
        ));
    }

    let floor_path = dir.join(crate::PROVIDER_FLOOR_FILENAME);
    let floor_text = fs::read_to_string(&floor_path).map_err(|e| {
        format!(
            "reading durable provider-floor file {}: {e}",
            floor_path.display()
        )
    })?;
    if floor_text.lines().next() != Some(FLOOR_HEADER) {
        return Err(format!(
            "durable provider-floor file {} has an invalid or corrupt header",
            floor_path.display()
        ));
    }
    Ok(())
}

/// Lowercase-hex encode (the same canonical form the seam's identities use).
fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from_digit((b >> 4) as u32, 16).expect("nibble"));
        out.push(char::from_digit((b & 0x0f) as u32, 16).expect("nibble"));
    }
    out
}

/// Decode lowercase hex to bytes; `None` on an odd length or a non-hex char (fail
/// closed - a malformed line is skipped, never half-parsed).
fn from_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let hi = (bytes[i] as char).to_digit(16)?;
        let lo = (bytes[i + 1] as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
        i += 2;
    }
    Some(out)
}

fn hex32(s: &str) -> Option<[u8; 32]> {
    from_hex(s)?.try_into().ok()
}

/// Build a unique sibling temp path in the same directory as `path` so concurrent writes
/// never collide on a shared `.tmp` filename.
fn unique_temp_path(path: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("state");
    let tmp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    }
}

/// Fsync a directory entry so renames/creations inside it are durable across power loss.
fn fsync_dir(dir: &Path) -> std::io::Result<()> {
    let target = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    fs::File::open(target)?.sync_all()
}

/// Atomically replace `path`'s contents with `text` (write a unique sibling temp, fsync it,
/// rename into place, then fsync the containing directory). A rename within a directory is
/// atomic on POSIX, so a reader/crash sees either the whole old file or the whole new file,
/// never a torn write, and distinct per-write temp names prevent concurrent writers from
/// clobbering each other's temp file.
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let parent = path.parent();
    if let Some(parent) = parent
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let tmp = unique_temp_path(path);
    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    // Fsync the parent directory so the rename (the file's new identity) is itself durable.
    if let Some(parent) = parent {
        fsync_dir(parent)?;
    }
    Ok(())
}

// -------------------------------------------------------------------------
// Directory floor: `(ContentKey, NodeId, SlotFloor)` lines.
//   A <key-hex> <record-wire-hex>              (active: the whole frozen-wire record)
//   W <key-hex> <provider-hex> <seq> <expiry>  (tombstone floor)
// -------------------------------------------------------------------------

/// Serialize the exported floors to the durable text form.
pub fn serialize_floors(floors: &[(ContentKey, NodeId, SlotFloor)]) -> String {
    let mut out = String::from(FLOOR_HEADER);
    out.push('\n');
    for (key, provider, floor) in floors {
        match floor {
            SlotFloor::Active(record) => {
                // The whole record goes to disk via the FROZEN wire codec, so reload
                // re-verifies its signature and self-consistency (defense in depth) and no
                // field can drift. `encode` only fails on an over-cap record, which the
                // store never holds (it only ever admitted decoded, in-cap records).
                match encode_provider_record(record) {
                    Ok(bytes) => {
                        out.push_str(&format!(
                            "A {} {}\n",
                            to_hex(key.as_bytes()),
                            to_hex(&bytes)
                        ));
                    }
                    Err(why) => {
                        tracing::error!(%why, "skipping un-encodable active floor on persist");
                    }
                }
            }
            SlotFloor::Withdrawn { sequence, expiry } => {
                out.push_str(&format!(
                    "W {} {} {} {}\n",
                    to_hex(key.as_bytes()),
                    to_hex(provider.as_bytes()),
                    sequence,
                    expiry
                ));
            }
        }
    }
    out
}

/// Parse the durable text form back into floors. Fails closed (`Err`) on an unknown or
/// corrupt header line so a damaged file never silently empties the anti-rollback floor.
/// Individual malformed data lines are logged and skipped so one bad line degrades only
/// its own slot.
pub fn deserialize_floors(text: &str) -> std::io::Result<Vec<(ContentKey, NodeId, SlotFloor)>> {
    let mut out = Vec::new();
    let mut lines = text.lines();
    match lines.next() {
        Some(FLOOR_HEADER) => {}
        other => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unknown or corrupt provider-floor header: {other:?}"),
            ));
        }
    }
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        match parse_floor_line(line) {
            Some(entry) => out.push(entry),
            None => tracing::warn!(line, "skipping malformed provider-floor line"),
        }
    }
    Ok(out)
}

fn parse_floor_line(line: &str) -> Option<(ContentKey, NodeId, SlotFloor)> {
    let mut parts = line.split(' ');
    match parts.next()? {
        "A" => {
            let key = ContentKey::from_bytes(hex32(parts.next()?)?);
            let bytes = from_hex(parts.next()?)?;
            if parts.next().is_some() {
                return None; // trailing field
            }
            // Reload through the FROZEN decode (now=0 so a live-when-saved record is not
            // rejected as stale merely because the reader's clock advanced). WrongKey
            // cannot fire: the stored key IS the record's own key.
            match decode_provider_assertion(&bytes, &key, 0) {
                Ok(ProviderAssertion::Provide(record)) => {
                    let provider = record.provider;
                    Some((key, provider, SlotFloor::Active(record)))
                }
                // A withdrawal was never stored on an `A` line; anything else is malformed.
                _ => None,
            }
        }
        "W" => {
            let key = ContentKey::from_bytes(hex32(parts.next()?)?);
            let provider = NodeId::from_bytes(hex32(parts.next()?)?);
            let sequence: u64 = parts.next()?.parse().ok()?;
            let expiry: u64 = parts.next()?.parse().ok()?;
            if parts.next().is_some() {
                return None;
            }
            Some((key, provider, SlotFloor::Withdrawn { sequence, expiry }))
        }
        _ => None,
    }
}

/// Persist floors to `path` (atomic), PROPAGATING any I/O error. The durable floor's
/// anti-rollback claim is only as good as this write, so the CALLER (the
/// [`crate::floor_store::FloorStore`]) fail-closes on repeated failures rather than
/// logging-and-continuing (the announce path does the same via
/// [`save_seqs_checked`]).
pub fn save_floors(path: &Path, floors: &[(ContentKey, NodeId, SlotFloor)]) -> std::io::Result<()> {
    write_atomic(path, &serialize_floors(floors))
}

/// Load floors from `path`. An ABSENT file is first creation - `Ok` with an empty floor.
/// Any OTHER read or header error (unreadable, non-UTF-8 bytes, or corrupt header) is
/// PROPAGATED so a durable caller fails closed rather than silently restarting from an
/// empty floor.
pub fn load_floors(path: &Path) -> std::io::Result<Vec<(ContentKey, NodeId, SlotFloor)>> {
    match fs::read_to_string(path) {
        Ok(text) => deserialize_floors(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(why) => Err(why),
    }
}

// -------------------------------------------------------------------------
// Announcer per-key sequence: `<key-hex> <seq> <expiry>` lines.
// -------------------------------------------------------------------------

/// Serialize the announcer's per-key `(sequence, expiry)` floor.
pub fn serialize_seqs(seqs: &[(ContentKey, u64, u64)]) -> String {
    let mut out = String::from(SEQ_HEADER);
    out.push('\n');
    for (key, sequence, expiry) in seqs {
        out.push_str(&format!(
            "{} {} {}\n",
            to_hex(key.as_bytes()),
            sequence,
            expiry
        ));
    }
    out
}

/// Parse the announcer's per-key `(sequence, expiry)` floor. Fails closed (`Err`) on an
/// unknown or corrupt header line; skips individual malformed data lines with a warning.
pub fn deserialize_seqs(text: &str) -> std::io::Result<Vec<(ContentKey, u64, u64)>> {
    let mut out = Vec::new();
    let mut lines = text.lines();
    match lines.next() {
        Some(SEQ_HEADER) => {}
        other => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unknown or corrupt announce-seq header: {other:?}"),
            ));
        }
    }
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        match parse_seq_line(line) {
            Some(entry) => out.push(entry),
            None => tracing::warn!(line, "skipping malformed announce-seq line"),
        }
    }
    Ok(out)
}

fn parse_seq_line(line: &str) -> Option<(ContentKey, u64, u64)> {
    let mut parts = line.split(' ');
    let key = ContentKey::from_bytes(hex32(parts.next()?)?);
    let sequence: u64 = parts.next()?.parse().ok()?;
    let expiry: u64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((key, sequence, expiry))
}

/// Persist the announcer's per-key sequence floor to `path`, PROPAGATING any I/O error.
/// Both announce and withdraw use this fail-closed path (save-before-publish) so a save
/// failure refuses the DHT publish rather than silently degrading to non-durable. Includes
/// the parent-dir fsync of [`write_atomic`], so on `Ok` the sequence is durably on disk.
pub fn save_seqs_checked(path: &Path, seqs: &[(ContentKey, u64, u64)]) -> std::io::Result<()> {
    write_atomic(path, &serialize_seqs(seqs))
}

/// Sweep expired sequence entries (`expiry <= now`), deduplicate by key keeping the highest
/// monotonic `(sequence, expiry)`, and enforce `cap` so an oversized file on disk cannot
/// bypass the in-session bound at startup.
pub fn sweep_and_cap_seqs(
    entries: Vec<(ContentKey, u64, u64)>,
    now: u64,
    cap: usize,
) -> Vec<(ContentKey, u64, u64)> {
    let cap = cap.max(1);
    let mut dedup: HashMap<ContentKey, (u64, u64)> = HashMap::new();
    for (key, sequence, expiry) in entries {
        if expiry <= now {
            continue;
        }
        dedup
            .entry(key)
            .and_modify(|cur| {
                if sequence > cur.0 || (sequence == cur.0 && expiry > cur.1) {
                    *cur = (sequence, expiry);
                }
            })
            .or_insert((sequence, expiry));
    }
    let mut live: Vec<(ContentKey, u64, u64)> = dedup
        .into_iter()
        .map(|(k, (seq, exp))| (k, seq, exp))
        .collect();
    if live.len() > cap {
        let dropped = live.len() - cap;
        tracing::warn!(
            total = live.len(),
            cap,
            dropped,
            "durable announce-seq file exceeded entry cap on reload; retaining longest-lived entries"
        );
        live.sort_unstable_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.0.as_bytes().cmp(b.0.as_bytes()))
        });
        live.truncate(cap);
    }
    live
}

/// Load the announcer's per-key sequence floor with explicit `now` and `cap` for TTL sweep
/// and startup bound enforcement. Propagates read/header errors (fail-closed) while treating
/// an absent file as an empty floor.
pub fn load_seqs_checked(
    path: &Path,
    now: u64,
    cap: usize,
) -> std::io::Result<Vec<(ContentKey, u64, u64)>> {
    let raw = match fs::read_to_string(path) {
        Ok(text) => deserialize_seqs(&text)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(why) => return Err(why),
    };
    Ok(sweep_and_cap_seqs(raw, now, cap))
}

/// Load the announcer's per-key sequence floor with explicit `now` and `cap` for TTL sweep
/// and startup bound enforcement.
pub fn load_seqs_bounded(path: &Path, now: u64, cap: usize) -> Vec<(ContentKey, u64, u64)> {
    match load_seqs_checked(path, now, cap) {
        Ok(entries) => entries,
        Err(why) => {
            tracing::error!(%why, path = %path.display(), "could not read announce sequence");
            Vec::new()
        }
    }
}

/// Load the announcer's per-key sequence floor, sweeping expired entries and enforcing
/// [`crate::floor_store::DEFAULT_STORE_CAP`] at startup.
pub fn load_seqs(path: &Path) -> Vec<(ContentKey, u64, u64)> {
    load_seqs_bounded(
        path,
        crate::unix_now(),
        crate::floor_store::DEFAULT_STORE_CAP,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use peer_fabric::{Blake3Digest, ProviderRecord, TransportOffer, sign_provider_record};

    fn a_record(seed: u8, seq: u64, expiry: u64) -> (ContentKey, NodeId, ProviderRecord) {
        let sk = SigningKey::from_bytes(&[seed; 32]);
        let provider = NodeId::from_bytes(sk.verifying_key().to_bytes());
        let key = ContentKey::derive_from_signed_nar_hash(&[seed; 32]);
        let record = ProviderRecord {
            key,
            content: Blake3Digest::from_bytes([0xaa; 32]),
            provider,
            offers: vec![TransportOffer::libp2p(provider)],
            sequence: seq,
            issued_at: 0,
            expiry,
            signature: [0u8; 64],
        };
        (key, provider, sign_provider_record(&sk, &record))
    }

    #[test]
    fn active_floor_round_trips_through_the_frozen_wire() {
        let (key, provider, record) = a_record(9, 5, 1_000_000);
        let floors = vec![(key, provider, SlotFloor::Active(record.clone()))];
        let text = serialize_floors(&floors);
        let back = deserialize_floors(&text).expect("valid floor header");
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].0, key);
        assert_eq!(back[0].1, provider);
        assert_eq!(back[0].2, SlotFloor::Active(record));
    }

    #[test]
    fn withdrawn_floor_round_trips() {
        let (key, provider, _) = a_record(10, 0, 0);
        let floors = vec![(
            key,
            provider,
            SlotFloor::Withdrawn {
                sequence: 7,
                expiry: 2_000,
            },
        )];
        let text = serialize_floors(&floors);
        let back = deserialize_floors(&text).expect("valid floor header");
        assert_eq!(back.len(), 1);
        assert_eq!(
            back[0].2,
            SlotFloor::Withdrawn {
                sequence: 7,
                expiry: 2_000
            }
        );
    }

    #[test]
    fn a_corrupt_line_is_skipped_not_fatal() {
        let (key, provider, record) = a_record(11, 3, 1_000_000);
        let mut text = serialize_floors(&[(key, provider, SlotFloor::Active(record))]);
        text.push_str("Z not a real line\n");
        text.push_str("A deadbeef zzzz\n");
        assert_eq!(deserialize_floors(&text).expect("valid header").len(), 1);
    }

    #[test]
    fn seq_floor_round_trips() {
        let key = ContentKey::derive_from_signed_nar_hash(&[3; 32]);
        let text = serialize_seqs(&[(key, 12, 9_999)]);
        let back = deserialize_seqs(&text).expect("valid seq header");
        assert_eq!(back, vec![(key, 12, 9_999)]);
    }

    #[test]
    fn unknown_header_fails_closed() {
        assert!(deserialize_floors("garbage header\nA x y\n").is_err());
        assert!(deserialize_seqs("garbage\nx 1 2\n").is_err());
    }

    #[test]
    fn unique_temp_path_differs_per_write_and_concurrent_writes_never_clobber() {
        let dir = std::env::temp_dir().join(format!(
            "nix-p2p-atomic-unique-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("announce-seq-v1.txt");

        let t1 = unique_temp_path(&target);
        let t2 = unique_temp_path(&target);
        assert_ne!(t1, t2, "each write must allocate a distinct temp filename");
        assert_eq!(t1.parent(), Some(dir.as_path()));
        assert_eq!(t2.parent(), Some(dir.as_path()));

        let handles: Vec<_> = (0..8u64)
            .map(|worker| {
                let target = target.clone();
                std::thread::spawn(move || {
                    for i in 0..25u64 {
                        let key = ContentKey::from_bytes([worker as u8; 32]);
                        let payload = serialize_seqs(&[(key, i + 1, 10_000)]);
                        write_atomic(&target, &payload)
                            .expect("concurrent write_atomic must not collide on temp file");
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("writer thread joined");
        }
        let final_text = fs::read_to_string(&target).expect("target file exists");
        let parsed = deserialize_seqs(&final_text).expect("valid seq header");
        assert_eq!(
            parsed.len(),
            1,
            "final file must be a whole, valid snapshot"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_dir_lock_fails_loud_while_held_and_releases_on_drop() {
        let dir = std::env::temp_dir().join(format!(
            "nix-p2p-state-lock-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);

        let guard = StateDirLock::acquire(&dir).expect("first lock acquisition succeeds");
        assert!(
            dir.join(STATE_LOCK_FILENAME).exists(),
            "lock file is created under state_dir"
        );
        let err = StateDirLock::acquire(&dir)
            .err()
            .expect("second concurrent lock acquisition on same state_dir must fail loud");
        assert!(
            err.contains("already locked"),
            "error must clearly report lock contention, got: {err}"
        );

        drop(guard);
        let _reacquired =
            StateDirLock::acquire(&dir).expect("lock can be reacquired after prior holder drops");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn security_sec42_checked_reload_never_truncates_live_counters() {
        let path = std::env::temp_dir().join(format!("sec42-{}", libp2p::PeerId::random()));
        let first = ContentKey::from_bytes([1; 32]);
        let second = ContentKey::from_bytes([2; 32]);
        save_seqs_checked(&path, &[(first, 7, 101), (second, 3, 200)]).unwrap();
        let full = load_seqs_checked(&path, 100, 1);
        let reclaimed = load_seqs_checked(&path, 101, 1);
        fs::remove_file(path).unwrap();
        assert_eq!(reclaimed.unwrap(), vec![(second, 3, 200)]);
        assert!(full.is_err(), "live sequence silently dropped: {full:?}");
    }

    #[test]
    fn load_seqs_bounded_sweeps_expired_deduplicates_and_enforces_cap() {
        let dir = std::env::temp_dir().join(format!(
            "nix-p2p-seq-bound-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("announce-seq-v1.txt");

        let now = 1_000u64;
        let mut entries = Vec::new();
        // 5 expired entries that must be swept on reload.
        for i in 0..5u8 {
            entries.push((ContentKey::from_bytes([i; 32]), 10, now - u64::from(i)));
        }
        // 8 live entries exceeding cap=4, plus a lower-seq duplicate for one key.
        for i in 10..18u8 {
            entries.push((
                ContentKey::from_bytes([i; 32]),
                u64::from(i),
                now + u64::from(i) * 100,
            ));
        }
        // Stale duplicate for key 17 with lower sequence: must NOT regress seq 17 -> 2.
        entries.push((ContentKey::from_bytes([17u8; 32]), 2, now + 9_999));

        save_seqs_checked(&path, &entries).unwrap();
        let loaded = load_seqs_bounded(&path, now, 4);
        assert_eq!(
            loaded.len(),
            4,
            "oversized announce-seq file must be capped at startup"
        );
        assert!(
            loaded.iter().all(|(_, _, exp)| *exp > now),
            "no expired sequence entry may survive reload"
        );
        let key17 = loaded
            .iter()
            .find(|(k, _, _)| *k == ContentKey::from_bytes([17u8; 32]))
            .expect("longest-lived live key 17 retained");
        assert_eq!(
            key17.1, 17,
            "duplicate lower-sequence line must not regress the higher floor"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
