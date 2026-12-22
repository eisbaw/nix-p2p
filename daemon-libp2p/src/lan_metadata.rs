//! Explicitly trusted LAN metadata, backed by the local Nix store and existing
//! verified supply/announcement path. Pool keys never enter PublicNarAllowlist.

use fabric_libp2p::holdings::LocalHoldings;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
mod journal;
use daemon_core::availability::{PersistError, PersistedRegistration};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine;
use daemon_core::source::{NarinfoSource, SourceError, StoreHash, UpstreamResponse};
use daemon_core::{AvailabilityIndex, NarHashKey, PeerDeriveLedger, StorePath, TrustedNarKeys};
use ed25519_dalek::{Signer, SigningKey};
use fabric_libp2p::metadata::{
    LAN_METADATA_TIMEOUT, LanMetadataSource, MAX_LAN_NARINFO, valid_store_hash,
};
use fabric_libp2p::{Libp2pFabric, PeerId, SwarmHandle};
use http_body_util::{BodyExt, Full};
use peer_fabric::{AnnounceBudget, Blake3Digest, NodeId, PeerFabric, ServeBudget};
use tokio::io::AsyncReadExt;

use crate::{
    InitialAnnounceConfig, LanShare, ProviderRelayReadiness, announce_store_provisions,
    verify_store_provisions_cancellable,
};

pub struct LanSigningKey {
    name: String,
    key: SigningKey,
}

impl LanSigningKey {
    pub fn load(path: &str) -> Result<Self, String> {
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("reading LAN signing key: {e}"))?;
        Self::parse(text.trim())
    }

    fn parse(text: &str) -> Result<Self, String> {
        let (name, value) = text
            .split_once(':')
            .ok_or("LAN key must use Nix name:base64 format")?;
        if name.is_empty() || name.bytes().any(|b| b.is_ascii_whitespace() || b == b';') {
            return Err("invalid LAN key name".into());
        }
        let raw = base64::engine::general_purpose::STANDARD
            .decode(value)
            .map_err(|_| "invalid LAN secret key encoding")?;
        let pair: [u8; 64] = raw
            .try_into()
            .map_err(|_| "LAN secret key must contain 64 bytes")?;
        let key = SigningKey::from_keypair_bytes(&pair)
            .map_err(|_| "inconsistent LAN signing keypair")?;
        Ok(Self {
            name: name.into(),
            key,
        })
    }

    pub fn holdings_certificate(&self, peer: PeerId) -> [u8; 96] {
        let mut proof = [0; 96];
        proof[..32].copy_from_slice(&self.key.verifying_key().to_bytes());
        proof[32..].copy_from_slice(
            &self
                .key
                .sign(&fabric_libp2p::holdings::holdings_certificate_message(peer))
                .to_bytes(),
        );
        proof
    }

    pub fn public_key(&self) -> String {
        format!(
            "{}:{}",
            self.name,
            base64::engine::general_purpose::STANDARD.encode(self.key.verifying_key().to_bytes())
        )
    }

    /// Sign unsigned local outputs only. A relay carries every original signature,
    /// even one with the same key name, so consumers can verify the original signer.
    #[cfg(test)]
    fn sign(
        &self,
        path: &str,
        hash: NarHashKey,
        size: u64,
        refs: &[String],
        store_sigs: &[String],
    ) -> Vec<u8> {
        Self::encode(Some(self), path, hash, size, refs, store_sigs).unwrap()
    }

    fn encode(
        signer: Option<&Self>,
        path: &str,
        hash: NarHashKey,
        size: u64,
        refs: &[String],
        store_sigs: &[String],
    ) -> Option<Vec<u8>> {
        let references = refs
            .iter()
            .map(|p| p.rsplit('/').next().unwrap_or(p))
            .collect::<Vec<_>>()
            .join(" ");
        let hash_text = hash.to_string();
        let digest = hash_text.strip_prefix("sha256:").expect("canonical sha256");
        let mut text = format!(
            "StorePath: {path}\nURL: nar/{digest}.nar\nCompression: none\nFileHash: {hash}\nFileSize: {size}\nNarHash: {hash}\nNarSize: {size}\nReferences: {references}\n"
        );
        if store_sigs.is_empty() {
            let signer = signer?;
            let fingerprint = format!("1;{path};{hash};{size};{}", refs.join(","));
            let signature = signer.key.sign(fingerprint.as_bytes());
            let encoded = base64::engine::general_purpose::STANDARD.encode(signature.to_bytes());
            text.push_str(&format!("Sig: {}:{encoded}\n", signer.name));
        } else {
            for sig in store_sigs {
                text.push_str("Sig: ");
                text.push_str(sig);
                text.push('\n');
            }
        }
        Some(text.into_bytes())
    }
}

/// Maximum distinct dynamic servable store paths a LAN node retains in its alias
/// registry, canonical supply store, and pre-signed answer map. Sized for a desktop
/// store (~150k paths); past the configured `path_limit` (clamped here), least-recently-used
/// paths are deterministically evicted on new admissions.
pub const MAX_LAN_SERVABLE_PATHS: usize = fabric_libp2p::MAX_LAN_SERVABLE_PATHS;
/// On-disk byte ceiling for the persisted canonical supply store and alias registry
/// (~220-260 B per path -> ~39 MiB at 150k paths, 64 MiB with headroom).
const MAX_LAN_STATE_BYTES: usize = 64 * 1024 * 1024;

#[cfg_attr(not(test), derive(Clone))]
struct VerifiedAlias {
    key: NarHashKey,
    path: StorePath,
    derived: daemon_core::DerivedNar,
    /// Monotonic recency counter for deterministic LRU eviction (in-memory only).
    last_used: u64,
}

// Reconcile is synchronous. Thread-local counters isolate its work from
// concurrent tests and capture clones performed inside HashMap::clone.
#[cfg(test)]
std::thread_local! {
    static ALIAS_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ALIAS_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ALIAS_RECORDS_WRITTEN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LAN_INDEX_RECORDS_WRITTEN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
impl Clone for VerifiedAlias {
    fn clone(&self) -> Self {
        ALIAS_COPIES.with(|n| n.set(n.get() + 1));
        Self {
            key: self.key,
            path: self.path.clone(),
            derived: self.derived,
            last_used: self.last_used,
        }
    }
}

struct AliasMap {
    journal: journal::Journal,
    next_use: u64,
    paths: HashMap<String, VerifiedAlias>,
    /// Derived from the durable paths at open. Only update after save
    /// succeeds, under the same lock as the corresponding paths change.
    by_nar: HashMap<NarHashKey, BTreeSet<String>>,
    // Every insertion and touch receives a unique monotone sequence.
    order: BTreeMap<u64, String>,
}

impl AliasMap {
    fn new(next_use: u64, paths: HashMap<String, VerifiedAlias>) -> Self {
        let mut by_nar = HashMap::<_, BTreeSet<_>>::new();
        let mut order = BTreeMap::new();
        for (hash, alias) in &paths {
            by_nar.entry(alias.key).or_default().insert(hash.clone());
            order.insert(alias.last_used, hash.clone());
        }
        Self {
            journal: journal::Journal::default(),
            next_use,
            paths,
            by_nar,
            order,
        }
    }

    fn unlink(&mut self, hash: &str) {
        if let Some(old) = self.paths.remove(hash) {
            self.order.remove(&old.last_used);
            let group = self.by_nar.get_mut(&old.key).expect("indexed LAN alias");
            #[cfg(test)]
            ALIAS_VISITS.with(|n| n.set(n.get() + 1));
            group.remove(hash);
            if group.is_empty() {
                self.by_nar.remove(&old.key);
            }
        }
    }
}

/// Admitted output paths are the durable source of truth. AvailabilityIndex
/// keeps one chosen backing per NarHash; this registry retains equal-NAR aliases
/// so losing that backing does not lose another admitted, still-live output.
/// When full, valid new admissions evict the least-recently-used alias.
struct LanAliases {
    file: Option<PathBuf>,
    limit: usize,
    // Commit workers hold this through disk sync. Async callers must yield
    // while waiting for the same transaction, including warm cache hits.
    state: tokio::sync::Mutex<AliasMap>,
    committed_len: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    after_commit: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl LanAliases {
    fn path_hash(path: &StorePath) -> Result<String, String> {
        let hash = path
            .as_path()
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.split_once('-'))
            .map(|(hash, _)| hash)
            .filter(|hash| valid_store_hash(hash))
            .ok_or("invalid LAN alias store path")?;
        Ok(hash.to_owned())
    }

    fn open(
        file: PathBuf,
        limit: usize,
        legacy: &[daemon_core::availability::PersistedRegistration],
        excluded: &HashSet<NarHashKey>,
    ) -> Result<Self, String> {
        let mut next_use = 1u64;
        let mut journal = journal::Journal::default();
        let (mut paths, migrated) = match journal::read(&file)? {
            Some(bytes) => {
                // A former dynamic alias can now be an explicit provision.
                // Enforce the dynamic limit only after removing these keys.
                if let Some(rows) = journal.replay(&bytes, MAX_LAN_SERVABLE_PATHS)? {
                    let mut paths = HashMap::new();
                    for (id, reg) in rows {
                        let derived = reg.derived.ok_or("missing LAN alias digest")?;
                        if derived.nar_size_uncompressed_nar == 0
                            || Self::path_hash(&reg.store_path)? != id
                        {
                            return Err("invalid LAN alias".into());
                        }
                        paths.insert(
                            id,
                            VerifiedAlias {
                                key: reg.key,
                                path: reg.store_path,
                                derived,
                                last_used: next_use,
                            },
                        );
                        next_use += 1;
                    }
                    (paths, false)
                } else {
                    // Full store path -> (NarHash, verified BLAKE3, uncompressed NarSize).
                    let raw: BTreeMap<String, (String, String, u64)> =
                        serde_json::from_slice(&bytes)
                            .map_err(|e| format!("invalid LAN alias state: {e}"))?;
                    if raw.len() > MAX_LAN_SERVABLE_PATHS {
                        return Err("LAN aliases exceed path budget".into());
                    }
                    let mut paths = HashMap::new();
                    for (path, (key, digest, size)) in raw {
                        let path = StorePath::new(path);
                        let key: NarHashKey =
                            key.parse().map_err(|_| "invalid LAN alias NarHash")?;
                        let blake3 = digest.parse().map_err(|_| "invalid LAN alias digest")?;
                        if size == 0 {
                            return Err("zero LAN alias NarSize".into());
                        }
                        let last_used = next_use;
                        next_use += 1;
                        if paths
                            .insert(
                                Self::path_hash(&path)?,
                                VerifiedAlias {
                                    key,
                                    path,
                                    derived: daemon_core::DerivedNar {
                                        blake3,
                                        nar_size_uncompressed_nar: size,
                                    },
                                    last_used,
                                },
                            )
                            .is_some()
                        {
                            return Err("ambiguous LAN alias store hash".into());
                        }
                    }
                    (paths, true)
                }
            }
            None => {
                let mut paths = HashMap::new();
                for reg in legacy {
                    let Some(derived) = reg.derived else {
                        continue;
                    };
                    let last_used = next_use;
                    next_use += 1;
                    paths.insert(
                        Self::path_hash(&reg.store_path)?,
                        VerifiedAlias {
                            key: reg.key,
                            path: reg.store_path.clone(),
                            derived,
                            last_used,
                        },
                    );
                }
                (paths, true)
            }
        };
        let original = paths.len();
        paths.retain(|_, alias| !excluded.contains(&alias.key));
        if paths.len() > limit {
            return Err("LAN alias path budget exhausted".into());
        }
        if migrated || original != paths.len() {
            journal.replace(&file, Self::snapshot(&paths)?)?;
        }
        let mut state = AliasMap::new(next_use, paths);
        state.journal = journal;
        Ok(Self::from_state(Some(file), limit, state))
    }

    fn from_state(file: Option<PathBuf>, limit: usize, state: AliasMap) -> Self {
        Self {
            file,
            limit,
            committed_len: std::sync::atomic::AtomicUsize::new(state.paths.len()),
            state: tokio::sync::Mutex::new(state),
            #[cfg(test)]
            after_commit: Mutex::default(),
        }
    }

    fn snapshot(paths: &HashMap<String, VerifiedAlias>) -> Result<journal::Changes, String> {
        paths
            .iter()
            .map(|(hash, alias)| {
                Ok((
                    hash.clone(),
                    Some(journal::row(alias.key, &alias.path, Some(alias.derived))?),
                ))
            })
            .collect()
    }

    fn commit(&self, state: &mut AliasMap, changes: journal::Changes) -> Result<(), String> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        let _written = state.journal.commit(file, changes, state.paths.len(), || {
            Self::snapshot(&state.paths)
        })?;
        #[cfg(test)]
        ALIAS_RECORDS_WRITTEN.with(|n| n.set(n.get() + _written));
        Ok(())
    }

    fn len(&self) -> usize {
        self.committed_len
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn update_len(&self, state: &AliasMap) {
        self.committed_len
            .store(state.paths.len(), std::sync::atomic::Ordering::Relaxed);
    }

    /// Only for synchronous initialization and blocking workers. A freshly
    /// constructed index has no competing readers even inside a runtime.
    fn blocking_state(&self) -> tokio::sync::MutexGuard<'_, AliasMap> {
        self.state
            .try_lock()
            .unwrap_or_else(|_| self.state.blocking_lock())
    }

    /// Record a live access so recently served paths are evicted last.
    fn touch(state: &mut AliasMap, hash: &str) {
        let seq = state.next_use;
        if let Some(alias) = state.paths.get_mut(hash) {
            let previous = std::mem::replace(&mut alias.last_used, seq);
            let name = state.order.remove(&previous).expect("indexed LAN recency");
            state.order.insert(seq, name);
            state.next_use = seq + 1;
        }
    }

    fn keys(&self) -> HashSet<NarHashKey> {
        let state = self.blocking_state();
        #[cfg(test)]
        ALIAS_VISITS.with(|n| n.set(n.get() + state.by_nar.len()));
        state.by_nar.keys().copied().collect()
    }

    fn paths_snapshot(&self) -> Vec<PathBuf> {
        self.blocking_state()
            .paths
            .values()
            .map(|alias| alias.path.as_path().to_path_buf())
            .collect()
    }

    async fn existing_paths(
        self: &Arc<Self>,
        mut exists: impl FnMut(&std::path::Path) -> bool + Send + 'static,
    ) -> Vec<PathBuf> {
        let aliases = self.clone();
        tokio::task::spawn_blocking(move || {
            aliases
                .paths_snapshot()
                .into_iter()
                .filter(|path| exists(path))
                .collect()
        })
        .await
        .expect("LAN startup path check worker failed")
    }

    #[cfg(test)]
    /// Returns `(provisions, evicted)` where `evicted` names the evicted store hash and,
    /// if no remaining alias shared its NarHash, the unregistered orphaned key.
    #[allow(clippy::type_complexity)]
    fn admit(
        &self,
        index: &AvailabilityIndex,
        key: NarHashKey,
        path: StorePath,
        size: u64,
        cancellation: &dyn daemon_core::availability::CancellationCheck,
    ) -> Result<
        (
            Vec<crate::StoreProvision>,
            Option<(String, Option<NarHashKey>)>,
        ),
        String,
    > {
        let mut evicted = None;
        let provisions =
            self.admit_with_eviction(index, key, path, size, cancellation, |hash, key| {
                evicted = Some((hash, key));
            })?;
        Ok((provisions, evicted))
    }

    /// Verify and admit one path, deterministically evicting the least-recently-used
    /// alias when at `self.limit`. Candidate verification runs BEFORE any eviction so a
    /// corrupt or cancelled candidate never evicts or replaces a healthy backing.
    /// Hand off retirement under the commit lock before any fallible follow-up.
    fn admit_with_eviction(
        &self,
        index: &AvailabilityIndex,
        key: NarHashKey,
        path: StorePath,
        size: u64,
        cancellation: &dyn daemon_core::availability::CancellationCheck,
        on_eviction: impl FnOnce(String, Option<NarHashKey>),
    ) -> Result<Vec<crate::StoreProvision>, String> {
        if self.limit == 0 {
            return Err("LAN alias path budget exhausted".into());
        }
        let hash = Self::path_hash(&path)?;
        // Verify before replacement or eviction. A corrupt candidate cannot retire a
        // healthy alias or its current backing.
        let derived = index
            .verify_candidate(key, &path, size, cancellation)
            .map_err(|e| e.to_string())?;
        {
            // Commit ownership before any further cancellation check. If the
            // requester leaves now, refresh still owns this verified binding.
            let mut state = self.blocking_state();
            let mut changes = Vec::new();
            let row = journal::row(key, &path, Some(derived))?;
            // Rebuilding a path can orphan its old NAR even below capacity.
            // Retire that registration before reserving space for the new one.
            let victim = if let Some(old) = state.paths.get(&hash) {
                (old.key != key).then(|| (hash.clone(), old.clone()))
            } else if state.paths.len() >= self.limit {
                state.order.first_key_value().map(|(_, h)| {
                    #[cfg(test)]
                    ALIAS_VISITS.with(|n| n.set(n.get() + 1));
                    (h.clone(), state.paths[h].clone())
                })
            } else {
                None
            };
            let mut orphaned_victim: Option<VerifiedAlias> = None;
            let evicted_info = if let Some((victim_hash, victim_alias)) = victim {
                if victim_hash != hash {
                    changes.push((victim_hash.clone(), None));
                }
                let orphaned =
                    victim_alias.key != key && state.by_nar[&victim_alias.key].len() == 1;
                if orphaned {
                    index
                        .unregister(&victim_alias.key)
                        .map_err(|e| e.to_string())?;
                    orphaned_victim = Some(victim_alias.clone());
                }
                Some((victim_hash, orphaned.then_some(victim_alias.key)))
            } else {
                None
            };
            let key_was_present = state.by_nar.contains_key(&key);
            if let Err(error) = index.register_verified(key, path.clone(), derived) {
                if let Some(victim_alias) = orphaned_victim {
                    let _ = index.register_verified(
                        victim_alias.key,
                        victim_alias.path,
                        victim_alias.derived,
                    );
                }
                return Err(error.to_string());
            }
            let seq = state.next_use;
            changes.push((hash.clone(), Some(row)));
            if let Err(error) = self.commit(&mut state, changes) {
                if !key_was_present {
                    let _ = index.unregister(&key);
                }
                if let Some(victim_alias) = orphaned_victim {
                    let _ = index.register_verified(
                        victim_alias.key,
                        victim_alias.path,
                        victim_alias.derived,
                    );
                }
                return Err(error);
            }
            if let Some((victim, _)) = &evicted_info
                && victim != &hash
            {
                state.unlink(victim);
            }
            // Both refresh and replacement re-index this hash exactly once.
            state.unlink(&hash);
            state.paths.insert(
                hash.clone(),
                VerifiedAlias {
                    key,
                    path,
                    derived,
                    last_used: seq,
                },
            );
            state.order.insert(seq, hash.clone());
            state.by_nar.entry(key).or_default().insert(hash);
            state.next_use = seq + 1;
            self.update_len(&state);
            if let Some((hash, retired)) = evicted_info {
                on_eviction(hash, retired);
            }
        }
        #[cfg(test)]
        if let Some(hook) = self.after_commit.lock().unwrap().take() {
            hook();
        }
        verify_store_provisions_cancellable(index, &[key], cancellation)
    }

    fn reconcile(
        &self,
        index: &AvailabilityIndex,
        key: NarHashKey,
        ledger: &PeerDeriveLedger,
        peer: &NodeId,
        cancellation: &dyn daemon_core::availability::CancellationCheck,
    ) -> Result<Option<Vec<crate::StoreProvision>>, String> {
        // Snapshot only this NAR's aliases. Filesystem probes for a normal
        // refresh must not stall unrelated admissions or touches.
        let mut live: Vec<_> = {
            let state = self.blocking_state();
            state
                .by_nar
                .get(&key)
                .into_iter()
                .flatten()
                .map(|hash| {
                    #[cfg(test)]
                    ALIAS_VISITS.with(|n| n.set(n.get() + 1));
                    state.paths[hash].clone()
                })
                .collect()
        };
        let original_len = live.len();
        // A probe error gives no evidence of GC. Leave the registration
        // intact and retry renewal on the next pass.
        let mut probe_error = None;
        live.retain(|alias| match alias.path.try_exists() {
            Ok(exists) => exists,
            Err(error) => {
                probe_error = Some(error);
                false
            }
        });
        if let Some(error) = probe_error {
            return Err(format!("LAN alias probe failed: {error}"));
        }
        let Some(first) = live
            .iter()
            .min_by(|a, b| a.path.as_path().cmp(b.path.as_path()))
        else {
            index.unregister(&key).map_err(|e| e.to_string())?;
            // Retain the aliases until the caller successfully withdraws, allowing retry.
            return Ok(None);
        };
        let current = index.supply_catalog().probe_record(&first.derived.blake3);
        let warm = current.as_ref().and_then(|record| {
            live.iter().find(|alias| {
                alias.path.as_path() == record.store_path
                    && alias.derived.nar_size_uncompressed_nar == record.declared_size
            })
        });
        let chosen = warm.unwrap_or(first);
        if warm.is_none() {
            if !ledger
                .try_admit_work(peer, chosen.derived.nar_size_uncompressed_nar, 1)
                .is_admitted()
            {
                return Err("LAN replacement verification work budget exhausted".into());
            }
            index
                .verify_and_register(
                    key,
                    chosen.path.clone(),
                    chosen.derived.nar_size_uncompressed_nar,
                    cancellation,
                )
                .map_err(|e| e.to_string())?;
        }
        let provisions = verify_store_provisions_cancellable(index, &[key], cancellation)?;
        if live.len() == original_len {
            return Ok(Some(provisions));
        }
        // GC was observed. Recheck against the current registry before
        // pruning so concurrent replacements survive.
        let mut state = self.blocking_state();
        let gone: Vec<_> = state
            .by_nar
            .get(&key)
            .into_iter()
            .flatten()
            .filter(|hash| {
                #[cfg(test)]
                ALIAS_VISITS.with(|n| n.set(n.get() + 1));
                matches!(state.paths[*hash].path.try_exists(), Ok(false))
            })
            .cloned()
            .collect();
        if !gone.is_empty() {
            self.commit(
                &mut state,
                gone.iter().map(|id| (id.clone(), None)).collect(),
            )?;
            for hash in gone {
                state.unlink(&hash);
            }
            self.update_len(&state);
        }
        Ok(Some(provisions))
    }

    fn remove_key(&self, key: NarHashKey) -> Result<(), String> {
        let mut state = self.blocking_state();
        let Some(group) = state.by_nar.get(&key) else {
            return Ok(());
        };
        let changes = group.iter().map(|id| (id.clone(), None)).collect();
        self.commit(&mut state, changes)?;
        for hash in state.by_nar.remove(&key).expect("committed alias group") {
            let old = state.paths.remove(&hash).expect("indexed LAN alias");
            state.order.remove(&old.last_used);
        }
        self.update_len(&state);
        Ok(())
    }
}

/// All authority is supplied at construction by the LAN-only composition root.
pub struct LocalLanMetadata {
    pub signer: Option<LanSigningKey>,
    pub relay_keys: TrustedNarKeys,
    pub diagnostics: bool,
    pub fabric: Arc<Libp2pFabric>,
    pub readiness: ProviderRelayReadiness,
    pub index: Arc<AvailabilityIndex>,
    pub lan: LanShare,
    pub identity_seed: [u8; 32],
    pub ledger: Arc<PeerDeriveLedger>,
    pub serve_budget: ServeBudget,
    pub announce_budget: AnnounceBudget,
    pub path_limit: usize,
    pub store_dir: PathBuf,
    aliases: Arc<LanAliases>,
    /// One publication lifecycle (admit, announce, renew, withdraw) per content identity
    /// at a time; different NARs proceed in parallel.
    key_locks: Arc<KeyedLocks<NarHashKey>>,
    /// One admission per store path at a time; a second lookup waits for the first.
    path_locks: KeyedLocks<String>,
    ttl_secs: u64,
    excluded: HashSet<NarHashKey>,
    static_nars: HashSet<u64>,
    /// Keys whose signature makes a held path public in the holdings (TASK-341).
    upstream_keys: TrustedNarKeys,
    work: Arc<tokio::sync::Semaphore>,
    retirement_slots: Arc<tokio::sync::Semaphore>,
    /// Pre-signed metadata of every servable path (admitted, or static supply), by store
    /// hash, with deterministic LRU eviction at `path_limit + excluded.len()`. A store
    /// path is immutable, so a lookup is answered from here while the path exists: no
    /// store scan, no `nix path-info`, no lock. This map is also what the LAN holdings
    /// exchange advertises. Entries leave when the store index loses the path, an alias
    /// is retired, or LRU eviction makes room for a newer admission.
    answers: Arc<Mutex<AnswerCache>>,
    /// Publish only once persisted paths are signed or conservatively marked custom.
    holdings_ready: std::sync::atomic::AtomicBool,
    /// Store hash -> file name of every entry in the store directory, maintained by
    /// [`LocalLanMetadata::start_store_index`] (rescanned only when the directory changes).
    /// `None` until the first scan finished.
    names: StoreNames,
    /// New store paths found by a rescan, admitted by the index task's next poll.
    pending_admission: Mutex<AdmissionQueue>,
    /// Local store metadata query provider (`nix path-info --json` in production).
    path_info: Arc<dyn PathInfoLookup>,
    /// Rate-limiting policy for background admission of pre-existing store paths at startup.
    startup_pace: StartupAdmissionPace,
}

/// The incremental `/nix/store` NAME index the LAN holdings exchange pushes, shared by
/// the custom-signing publisher ([`LocalLanMetadata`]) and the key-less store publisher
/// ([`StoreBackedHoldings`]): store hash -> file name of every entry in the store
/// directory, rescanned only when the directory's mtime moved. The inode tells a replaced
/// path (deleted and substituted again under the same name) from an unchanged one, and
/// the last scan's mtime makes "the store was unchanged since this scan" (the pushed
/// `store_quiet` flag) a single stat.
struct StoreNames {
    store_dir: PathBuf,
    /// `None` until the first scan finished.
    names: Mutex<Option<HashMap<String, StoreEntry>>>,
    scan: tokio::sync::Mutex<StoreScan>,
    revision: std::sync::atomic::AtomicU64,
    snapshot: Mutex<Option<PublishedSnapshot>>,
}

struct PublishedSnapshot {
    names_revision: u64,
    supply_revision: u64,
    holdings: Arc<LocalHoldings>,
}

impl StoreNames {
    fn new(store_dir: PathBuf) -> Self {
        StoreNames {
            store_dir,
            names: Mutex::new(None),
            scan: tokio::sync::Mutex::new(StoreScan::default()),
            revision: Default::default(),
            snapshot: Mutex::default(),
        }
    }

    /// Cache one immutable snapshot shared with the publisher. Sample both
    /// revisions before enumeration so a mutation during a rebuild cannot
    /// be mistaken for part of that snapshot on the next tick.
    fn snapshot(
        &self,
        supply_revision: u64,
        build: impl FnOnce(bool) -> LocalHoldings,
    ) -> Arc<LocalHoldings> {
        let mut cached = self.snapshot.lock().expect("holdings snapshot poisoned");
        let quiet = self.is_quiet();
        let names_revision = self.revision.load(std::sync::atomic::Ordering::Acquire);
        if let Some(previous) = cached.as_ref()
            && previous.names_revision == names_revision
            && previous.supply_revision == supply_revision
            && previous.holdings.store_quiet == quiet
        {
            return previous.holdings.clone();
        }
        let holdings = Arc::new(build(quiet));
        *cached = Some(PublishedSnapshot {
            names_revision,
            supply_revision,
            holdings: holdings.clone(),
        });
        holdings
    }

    /// The file name for `hash`; `None` while the first scan is still pending.
    fn name(&self, hash: &str) -> Option<String> {
        self.names
            .lock()
            .expect("store index poisoned")
            .as_ref()?
            .get(hash)
            .map(|entry| entry.name.clone())
    }

    /// Read the scanned names under the index lock, so a caller can keep its own lock
    /// ORDER (the holdings snapshot takes the index first, then its answers).
    fn with_names<R>(&self, read: impl FnOnce(Option<&HashMap<String, StoreEntry>>) -> R) -> R {
        let names = self.names.lock().expect("store index poisoned");
        read(names.as_ref())
    }

    fn len(&self) -> usize {
        self.with_names(|names| names.map_or(0, HashMap::len))
    }

    /// True iff the store directory's mtime is unchanged since the scan this index
    /// reflects (one stat per push tick): the index then names every entry that exists,
    /// so a "not held" from this snapshot is provable absence. A rescan in flight
    /// (`try_lock` refused) or a failed stat answers false - the safe direction keeps
    /// peers asking.
    fn is_quiet(&self) -> bool {
        let Ok(scan) = self.scan.try_lock() else {
            return false;
        };
        scan.mtime.is_some_and(|scanned| {
            std::fs::metadata(&self.store_dir)
                .and_then(|m| m.modified())
                .is_ok_and(|mtime| mtime == scanned)
        })
    }

    /// Record a path the daemon just fetched, ahead of the next rescan.
    fn index_path(&self, name: &str) {
        let Some(hash) = indexable_name(name) else {
            return;
        };
        let Ok(meta) = std::fs::symlink_metadata(self.store_dir.join(name)) else {
            return;
        };
        if let Some(names) = self.names.lock().expect("store index poisoned").as_mut() {
            use std::os::unix::fs::MetadataExt;
            let previous = names.insert(
                hash.to_owned(),
                StoreEntry {
                    name: name.to_owned(),
                    ino: meta.ino(),
                    fingerprint: fabric_libp2p::holdings::store_fingerprint(hash),
                },
            );
            if previous.is_none() {
                self.revision
                    .fetch_add(1, std::sync::atomic::Ordering::Release);
            }
        }
    }

    /// List the store directory and replace the index, returning the names that are new
    /// (or replaced) since the previous scan. The first scan returns none: the whole
    /// index is new, and callers bootstrap from the scan result instead.
    async fn rescan(&self) -> Result<Vec<String>, String> {
        let mut entries = tokio::fs::read_dir(&self.store_dir)
            .await
            .map_err(|e| format!("listing {}: {e}", self.store_dir.display()))?;
        let mut names = HashMap::new();
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|e| format!("listing {}: {e}", self.store_dir.display()))?
        {
            if let Some(name) = entry.file_name().to_str()
                && let Some(hash) = indexable_name(name)
            {
                names.insert(
                    hash.to_owned(),
                    StoreEntry {
                        name: name.to_owned(),
                        ino: entry.ino(),
                        fingerprint: fabric_libp2p::holdings::store_fingerprint(hash),
                    },
                );
            }
        }
        let added = {
            let mut index = self.names.lock().expect("store index poisoned");
            let added = match index.as_ref() {
                Some(old) => names
                    .iter()
                    .filter(|(hash, entry)| old.get(*hash) != Some(*entry))
                    .map(|(hash, entry)| (hash.clone(), entry.name.clone()))
                    .collect(),
                None => Vec::new(),
            };
            if !added.is_empty() || index.as_ref().is_none_or(|old| old.len() != names.len()) {
                self.revision
                    .fetch_add(1, std::sync::atomic::Ordering::Release);
            }
            *index = Some(names);
            added
        };
        Ok(added.into_iter().map(|(_, name)| name).collect())
    }

    /// Rescan only if the store directory's mtime moved since the last scan and the
    /// last scan is at least [`STORE_RESCAN_SPACING`] of its own duration ago.
    /// None means no scan ran. Some(empty) may report a deletion-only scan.
    async fn rescan_if_changed(&self) -> Result<Option<Vec<String>>, String> {
        let mut scan = self.scan.lock().await;
        let mtime = tokio::fs::metadata(&self.store_dir)
            .await
            .and_then(|m| m.modified())
            .map_err(|e| format!("stat {}: {e}", self.store_dir.display()))?;
        if scan.mtime == Some(mtime)
            || scan
                .finished
                .is_some_and(|at| at.elapsed() < scan.took * STORE_RESCAN_SPACING)
        {
            return Ok(None);
        }
        let started = std::time::Instant::now();
        let added = self.rescan().await?;
        *scan = StoreScan {
            mtime: Some(mtime),
            finished: Some(std::time::Instant::now()),
            took: started.elapsed(),
        };
        Ok(Some(added))
    }
}

/// When the store directory was last listed, and how long that took.
#[derive(Default)]
struct StoreScan {
    mtime: Option<SystemTime>,
    finished: Option<std::time::Instant>,
    took: Duration,
}

/// One store directory entry. The inode tells a replaced path (deleted and substituted
/// again under the same name, or an invalid leftover made valid) from an unchanged one.
#[derive(Clone, PartialEq, Eq)]
struct StoreEntry {
    name: String,
    ino: u64,
    /// Holdings fingerprint of the store hash (the 32-char name prefix), computed once
    /// at scan so the push tick copies the index into fingerprints without rehashing.
    fingerprint: u64,
}

/// A servable path's pre-signed narinfo and its holdings fingerprints.
#[derive(Clone)]
struct Signed {
    path: PathBuf,
    nar_hash: NarHashKey,
    bytes: Arc<[u8]>,
    /// Holdings fingerprints of the store hash and the NarHash, computed once.
    store_fingerprint: u64,
    nar_fingerprint: u64,
    /// Advertise unsigned-by-origin paths as custom hints. Consumers still check upstream.
    custom: bool,
}

/// Bounded map of pre-signed servable narinfos with deterministic LRU eviction:
/// touching or inserting a store hash moves it to most-recently-used; when full,
/// inserting a new store hash evicts the least-recently-used entry instead of dropping
/// the new arrival.
struct AnswerCache {
    #[cfg(test)]
    prune_passes: usize,
    revision: u64,
    limit: usize,
    next_use: u64,
    entries: HashMap<Arc<str>, (u64, Signed)>,
    /// Persisted aliases without a fresh signature verdict. Bounded by the
    /// startup registry. Never infer public status from a failed lookup.
    unresolved: HashSet<String>,
    order: BTreeMap<u64, Arc<str>>,
}

impl AnswerCache {
    fn new(limit: usize) -> Self {
        Self {
            #[cfg(test)]
            prune_passes: 0,
            revision: 0,
            limit,
            next_use: 1,
            entries: HashMap::new(),
            unresolved: HashSet::new(),
            order: BTreeMap::new(),
        }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn contains_key(&self, hash: &str) -> bool {
        self.entries.contains_key(hash)
    }

    fn get_and_touch(&mut self, hash: &str) -> Option<Signed> {
        let seq = self.next_use;
        let (old_seq, signed) = self.entries.get_mut(hash)?;
        let prev = *old_seq;
        *old_seq = seq;
        self.next_use = seq + 1;
        if let Some(key) = self.order.remove(&prev) {
            self.order.insert(seq, key);
        }
        Some(signed.clone())
    }

    fn insert(&mut self, hash: &str, signed: Signed) -> Option<String> {
        if self.limit == 0 {
            return None;
        }
        let mut evicted = None;
        if let Some((old_seq, _)) = self.entries.remove(hash) {
            self.order.remove(&old_seq);
        }
        while self.entries.len() >= self.limit {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            self.entries.remove(&oldest);
            evicted = Some(oldest.to_string());
        }
        let seq = self.next_use;
        self.next_use = seq + 1;
        let key: Arc<str> = Arc::from(hash);
        self.order.insert(seq, key.clone());
        self.unresolved.remove(hash);
        self.entries.insert(key, (seq, signed));
        self.revision = self.revision.wrapping_add(1);
        evicted
    }

    fn remove(&mut self, hash: &str) {
        if let Some((seq, _)) = self.entries.remove(hash) {
            self.revision = self.revision.wrapping_add(1);
            self.order.remove(&seq);
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(&str, &Signed) -> bool) {
        #[cfg(test)]
        {
            self.prune_passes += 1;
        }
        self.entries.retain(|hash, (seq, signed)| {
            let kept = keep(hash, signed);
            if !kept {
                self.revision = self.revision.wrapping_add(1);
                self.order.remove(seq);
            }
            kept
        });
    }

    #[cfg(test)]
    fn ordered_hashes(&self) -> Vec<String> {
        self.order.values().map(|h| h.to_string()).collect()
    }

    fn values(&self) -> impl Iterator<Item = &Signed> {
        self.entries.values().map(|(_, signed)| signed)
    }
}

/// Retry state travels with each name until it succeeds or expires. Other
/// builds and unrelated path churn cannot reset this name's retry budget.
#[derive(Clone)]
struct PendingAdmission {
    name: String,
    remaining: u32,
}

impl PendingAdmission {
    fn new(name: String) -> Self {
        Self {
            name,
            remaining: ADMISSION_ATTEMPTS,
        }
    }
}

/// Fresh arrivals and retries share one bounded batch. Even when the batch
/// is full, new store activity postpones admission until the next quiet period.
/// Overflow paths remain eligible for ordinary on-demand admission.
#[derive(Default)]
struct AdmissionQueue {
    names: BTreeMap<String, u32>,
    last_change: Option<tokio::time::Instant>,
}

impl AdmissionQueue {
    fn enqueue(&mut self, entry: PendingAdmission) {
        self.last_change = Some(tokio::time::Instant::now());
        if entry.name.ends_with(".drv") {
            return;
        }
        if let Some(remaining) = self.names.get_mut(&entry.name) {
            // A rescan during an outstanding retry must not refill its budget.
            *remaining = (*remaining).min(entry.remaining);
        } else if self.names.len() < MAX_ADMISSION_ATTEMPT_ENTRIES {
            self.names.insert(entry.name, entry.remaining);
        }
    }

    fn drain(&mut self) -> Vec<PendingAdmission> {
        self.last_change = None;
        std::mem::take(&mut self.names)
            .into_iter()
            .map(|(name, remaining)| PendingAdmission { name, remaining })
            .collect()
    }

    fn take_if_quiet(&mut self) -> Vec<PendingAdmission> {
        if self
            .last_change
            .is_some_and(|at| at.elapsed() >= STORE_QUIET_BEFORE_ADMISSION)
        {
            self.drain()
        } else {
            Vec::new()
        }
    }
}

/// Maximum distinct queued names between background admission batches.
const MAX_ADMISSION_ATTEMPT_ENTRIES: usize = 16_384;
/// How often the store directory's mtime is checked for added or removed paths. A rescan
/// that took t waits at least 20 t before the next one (a 130k-entry store lists in about
/// 200 ms, so a store that changes constantly during a build costs <= 5% of a core).
const STORE_INDEX_POLL: Duration = Duration::from_secs(1);
const STORE_RESCAN_SPACING: u32 = 20;
/// New store paths are admitted once no new path appeared for this long.
const STORE_QUIET_BEFORE_ADMISSION: Duration = Duration::from_secs(2);
/// Background admission attempts for a path that `nix path-info` does not report valid.
const ADMISSION_ATTEMPTS: u32 = 10;
/// Paths per `nix path-info` call when admitting store paths.
const PATH_INFO_BATCH: usize = 64;

/// Rate-limiting parameters for background admission of pre-existing store paths at
/// startup. Runs strictly sequentially (concurrency = 1, always leaving one of the two
/// verification work slots free for live LAN requests and fresh builds) and sleeps at
/// least `max(min_pace, verify_elapsed * duty_spacing)` between paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartupAdmissionPace {
    /// Quiet grace period after daemon startup before beginning low-priority backfill
    /// of pre-existing store paths, so immediate builds after a daemon start/restart
    /// face zero background admission CPU or disk contention.
    pub initial_delay: Duration,
    /// Minimum pause between admitting consecutive pre-existing paths (caps tiny-path
    /// rate to <= 10 paths/s at the 100 ms default).
    pub min_pace: Duration,
    /// Idle-to-work ratio: after a verification taking `t`, sleep at least
    /// `t * duty_spacing`, bounding startup CPU at `<= 1 / (1 + duty_spacing)` of one
    /// core (at 3: <= 25% of one core, ~1 path/s for a 235 ms verification).
    pub duty_spacing: u32,
}

impl StartupAdmissionPace {
    pub const DEFAULT: Self = Self {
        initial_delay: Duration::from_secs(30),
        min_pace: Duration::from_millis(100),
        duty_spacing: 3,
    };
}

/// Inter-path sleep after one startup verification that took `verify_elapsed`.
fn startup_admission_delay(verify_elapsed: Duration, pace: StartupAdmissionPace) -> Duration {
    verify_elapsed
        .saturating_mul(pace.duty_spacing)
        .max(pace.min_pace)
}

#[async_trait]
trait PathInfoLookup: Send + Sync {
    async fn query_one(&self, path: &str) -> Option<serde_json::Value>;
    async fn query_many(&self, paths: &[String]) -> Vec<(String, serde_json::Value)>;
}

struct NixPathInfo;

#[async_trait]
impl PathInfoLookup for NixPathInfo {
    async fn query_one(&self, path: &str) -> Option<serde_json::Value> {
        path_info(path).await
    }

    async fn query_many(&self, paths: &[String]) -> Vec<(String, serde_json::Value)> {
        let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        path_info_many(&refs).await
    }
}

/// Async per-key mutexes; an entry lives while someone holds or waits for it.
struct KeyedLocks<K> {
    locks: Mutex<HashMap<K, std::sync::Weak<tokio::sync::Mutex<()>>>>,
}

impl<K: std::hash::Hash + Eq + Clone> KeyedLocks<K> {
    fn new() -> Self {
        Self {
            locks: Mutex::new(HashMap::new()),
        }
    }

    async fn lock(&self, key: &K) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.locks.lock().expect("keyed locks poisoned");
            if let Some(lock) = locks.get(key).and_then(std::sync::Weak::upgrade) {
                lock
            } else {
                locks.retain(|_, weak| weak.strong_count() > 0);
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                locks.insert(key.clone(), Arc::downgrade(&lock));
                lock
            }
        };
        lock.lock_owned().await
    }
}

/// Single-use handoff between the pre-network supply check and the initial
/// holdings scan. No entries are read from disk or carried across restarts.
/// Larger registries continue through the existing bounded batch lookup.
#[derive(Default)]
pub struct KeylessRestart {
    answers: HashMap<PathBuf, Box<[u8]>>,
    payload_bytes: usize,
}

impl KeylessRestart {
    const MAX_ENTRIES: usize = 4096;
    const MAX_BYTES: usize = 4 * 1024 * 1024;

    fn retain(&mut self, path: &std::path::Path, bytes: Vec<u8>) {
        if self.answers.len() >= Self::MAX_ENTRIES
            || bytes.len() > Self::MAX_BYTES - self.payload_bytes
        {
            return;
        }
        self.payload_bytes += bytes.len();
        self.answers
            .insert(path.to_owned(), bytes.into_boxed_slice());
    }

    fn take_verified(
        &mut self,
        path: &std::path::Path,
        upstream: &TrustedNarKeys,
        relay: &TrustedNarKeys,
    ) -> Option<(NarHashKey, u64, Box<[u8]>)> {
        use daemon_core::public_allowlist::prove_public;
        let bytes = self.answers.remove(path)?;
        let proof = prove_public(&bytes, upstream)
            .or_else(|_| prove_public(&bytes, relay))
            .ok()?;
        let signed_path = bytes
            .strip_prefix(b"StorePath: ")?
            .split(|&b| b == b'\n')
            .next()?;
        (proof.store_hash == indexed_path_hash(path)?
            && signed_path == path.as_os_str().as_encoded_bytes())
        .then_some((proof.nar_hash, proof.nar_size, bytes))
    }
}

/// What `nix path-info --json` says about one path, as needed for a LAN narinfo.
struct PathMeta {
    nar_hash: NarHashKey,
    size: u64,
    refs: Vec<String>,
    /// Well-formed `name:base64` signatures Nix holds for the path.
    sigs: Vec<String>,
}

impl PathMeta {
    /// Check authority before registering, and again before advertising a restored alias.
    /// Keyless nodes may copy original signatures but cannot mint a replacement.
    fn for_supply(
        &self,
        path: &str,
        signer: Option<&LanSigningKey>,
        upstream: &TrustedNarKeys,
        relay: &TrustedNarKeys,
    ) -> Option<Vec<u8>> {
        let bytes = LanSigningKey::encode(
            signer,
            path,
            self.nar_hash,
            self.size,
            &self.refs,
            &self.sigs,
        )?;
        if bytes.len() > MAX_LAN_NARINFO {
            return None;
        }
        if signer.is_none()
            && daemon_core::public_allowlist::prove_public(&bytes, upstream).is_err()
            && daemon_core::public_allowlist::prove_public(&bytes, relay).is_err()
        {
            return None;
        }
        Some(bytes)
    }
}

fn parse_path_info(info: &serde_json::Value) -> Option<PathMeta> {
    let size = info.get("narSize")?.as_u64()?;
    let raw_hash = info.get("narHash")?.as_str()?;
    let nar_hash = if let Some(b64) = raw_hash.strip_prefix("sha256-") {
        NarHashKey::from_sha256_bytes(
            base64::engine::general_purpose::STANDARD
                .decode(b64)
                .ok()?
                .try_into()
                .ok()?,
        )
    } else {
        raw_hash.parse().ok()?
    };
    let mut refs: Vec<String> = info
        .get("references")?
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect::<Option<_>>()?;
    refs.sort();
    if refs
        .iter()
        .any(|p| !p.starts_with("/nix/store/") || p.contains(['\n', ';', ',']))
    {
        return None;
    }
    // Filtering malformed signatures could turn an imported path into an
    // apparently unsigned one and make this node endorse it. Reject it whole.
    let mut sigs = Vec::new();
    if let Some(value) = info.get("signatures").filter(|value| !value.is_null()) {
        let mut remaining = MAX_LAN_NARINFO;
        for value in value.as_array()? {
            let sig = value.as_str()?;
            remaining = remaining.checked_sub("Sig: \n".len() + sig.len())?;
            let (name, b64) = sig.split_once(':')?;
            if name.is_empty()
                || name.contains(|c: char| c.is_whitespace() || c.is_control())
                || b64.len() != 88
                || base64::engine::general_purpose::STANDARD.decode_slice(b64, &mut [0; 64])
                    != Ok(64)
            {
                return None;
            }
            sigs.push(sig.to_owned());
        }
    }
    Some(PathMeta {
        nar_hash,
        size,
        refs,
        sigs,
    })
}

/// Store hash of a store directory entry name, if it names a store path worth indexing.
fn indexable_name(name: &str) -> Option<&str> {
    let (hash, rest) = name.split_once('-')?;
    (valid_store_hash(hash) && !rest.is_empty() && !name.ends_with(".lock")).then_some(hash)
}

fn indexed_path_hash(path: &std::path::Path) -> Option<&str> {
    path.file_name()?.to_str().and_then(indexable_name)
}

pub struct LocalLanMetadataConfig {
    pub signer: Option<LanSigningKey>,
    pub relay_keys: TrustedNarKeys,
    pub diagnostics: bool,
    pub fabric: Arc<Libp2pFabric>,
    pub readiness: ProviderRelayReadiness,
    pub index: Arc<AvailabilityIndex>,
    pub lan: LanShare,
    pub identity_seed: [u8; 32],
    pub ledger: Arc<PeerDeriveLedger>,
    pub serve_budget: ServeBudget,
    pub announce_budget: AnnounceBudget,
    pub path_limit: usize,
    pub store_dir: PathBuf,
    pub state_file: Option<PathBuf>,
    pub ttl_secs: u64,
    pub excluded: HashSet<NarHashKey>,
    pub upstream_keys: TrustedNarKeys,
}

impl LocalLanMetadata {
    pub fn new(config: LocalLanMetadataConfig) -> Result<Self, String> {
        let LocalLanMetadataConfig {
            signer,
            relay_keys,
            diagnostics,
            fabric,
            readiness,
            index,
            lan,
            identity_seed,
            ledger,
            serve_budget,
            announce_budget,
            path_limit,
            store_dir,
            state_file,
            ttl_secs,
            excluded,
            upstream_keys,
        } = config;
        use daemon_core::IndexStore;
        let path_limit = path_limit.min(MAX_LAN_SERVABLE_PATHS);
        let (registrations, aliases) = if let Some(state_file) = state_file {
            let registrations = BoundedLanStore::new(state_file.clone(), path_limit)
                .load()
                .map_err(|e| e.to_string())?;
            let aliases = LanAliases::open(
                state_file.with_extension("aliases.json"),
                path_limit,
                &registrations,
                &excluded,
            )?;
            (registrations, aliases)
        } else {
            (
                Vec::new(),
                LanAliases::from_state(None, path_limit, AliasMap::new(1, HashMap::new())),
            )
        };
        let aliases = Arc::new(aliases);
        // A surviving, separately authorized alias may take over from a
        // deleted backing during refresh. Static provisions keep their own owner.
        let registered: HashSet<_> = index.registered_nar_hashes().into_iter().collect();
        let static_nars = registered
            .intersection(&excluded)
            .map(|key| fabric_libp2p::holdings::nar_fingerprint(key.as_bytes()))
            .collect();
        let owned = aliases.keys();
        // An interrupted initial admission can leave a chosen backing without a
        // committed alias. Only the durable alias registry owns dynamic supply.
        for reg in &registrations {
            if !owned.contains(&reg.key) && !excluded.contains(&reg.key) {
                index.unregister(&reg.key).map_err(|e| e.to_string())?;
            }
        }
        let answer_limit = path_limit.saturating_add(excluded.len());
        Ok(Self {
            signer,
            relay_keys,
            diagnostics,
            fabric,
            readiness,
            index,
            lan,
            identity_seed,
            ledger,
            serve_budget,
            announce_budget,
            path_limit,
            store_dir: store_dir.clone(),
            aliases,
            key_locks: Arc::new(KeyedLocks::new()),
            path_locks: KeyedLocks::new(),
            ttl_secs,
            excluded,
            static_nars,
            upstream_keys,
            work: Arc::new(tokio::sync::Semaphore::new(2)),
            answers: Arc::new(Mutex::new(AnswerCache::new(answer_limit))),
            retirement_slots: Arc::new(tokio::sync::Semaphore::new(8)),
            holdings_ready: std::sync::atomic::AtomicBool::new(false),
            names: StoreNames::new(store_dir.clone()),
            pending_admission: Mutex::new(AdmissionQueue::default()),
            path_info: Arc::new(NixPathInfo),
            startup_pace: StartupAdmissionPace::DEFAULT,
        })
    }

    #[cfg(test)]
    fn with_test_hooks(
        mut self,
        path_info: Arc<dyn PathInfoLookup>,
        startup_pace: StartupAdmissionPace,
    ) -> Self {
        self.path_info = path_info;
        self.startup_pace = startup_pace;
        self
    }

    /// Answer a LAN metadata request from the pre-signed map, or admit an indexed path
    /// on demand. Never scans the store: a path the store index does not know is "not held".
    async fn produce(&self, peer: PeerId, hash: &str) -> Option<Vec<u8>> {
        if !valid_store_hash(hash) {
            return None;
        }
        if let Some(bytes) = self.cached_answer(hash).await {
            return Some(bytes);
        }
        let name = match self.store_name(hash) {
            Some(name) => name,
            // A path built or fetched since the last rescan (a custom build asked for
            // right after it finished): list the store again only if it changed.
            None => {
                let _ = self.rescan_if_changed().await;
                self.store_name(hash)?
            }
        };
        let ledger_key =
            NodeId::from_bytes(*Blake3Digest::from_raw_nar(&peer.to_bytes()).as_bytes());
        if !self.ledger.try_admit_work(&ledger_key, 0, 1).is_admitted() {
            return None;
        }
        let _path = self.path_locks.lock(&hash.to_owned()).await;
        if let Some(bytes) = self.cached_answer(hash).await {
            return Some(bytes);
        }
        let path = self.store_dir.join(&name);
        let info = self.path_info.query_one(path.to_str()?).await?;
        self.admit(hash, path, &info, Some(ledger_key))
            .await
            .map_err(|why| tracing::debug!(hash, why, "LAN metadata request not admitted"))
            .ok()
    }

    /// The store index's file name for `hash`; a path added since the last rescan is
    /// looked up directly (one stat-free name check is impossible without the name).
    fn store_name(&self, hash: &str) -> Option<String> {
        self.names.name(hash)
    }

    /// Record a path the daemon just fetched, ahead of the next store rescan.
    fn index_path(&self, name: &str) {
        self.names.index_path(name)
    }

    /// Sign, verify, register and announce one path; on success its narinfo is servable.
    /// `ledger_key`: the requesting peer charged for the verification work; `None` for
    /// this node's own background admission of new store paths.
    async fn admit(
        &self,
        hash: &str,
        path: PathBuf,
        info: &serde_json::Value,
        ledger_key: Option<NodeId>,
    ) -> Result<Vec<u8>, &'static str> {
        let deadline = std::time::Instant::now() + LAN_METADATA_TIMEOUT;
        let path_text = path.to_str().ok_or("non-UTF-8 store path")?.to_owned();
        let meta = parse_path_info(info).ok_or("unusable nix path-info metadata")?;
        let PathMeta { nar_hash, size, .. } = meta;
        if size == 0 || size > self.serve_budget.max_nar_bytes_uncompressed_nar {
            return Err("NAR size outside the serve budget");
        }
        let bytes = meta
            .for_supply(
                &path_text,
                self.signer.as_ref(),
                &self.upstream_keys,
                &self.relay_keys,
            )
            .ok_or("metadata lacks an authorized signature or exceeds the size limit")?;
        // Existing static supply has its own publication owner. Never refresh
        // or withdraw its claim from the local-output manager.
        if self.excluded.contains(&nar_hash) {
            self.remember_answer(hash, &path, nar_hash, &bytes);
            return Ok(bytes);
        }
        // Reserve before locking the new key. A retiring key can itself
        // be awaiting re-admission, so waiting for a slot under the key
        // lock would allow a cycle. Only orphan withdrawals retain slots.
        let retirement = self
            .retirement_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "retirement slots closed")?;
        let publication = Arc::new(self.key_locks.lock(&nar_hash).await);
        if self.path_limit == 0 {
            return Err("LAN alias path budget exhausted");
        }
        if let Some(ledger_key) = ledger_key
            && !self
                .ledger
                .try_admit_work(&ledger_key, size, 1)
                .is_admitted()
        {
            return Err("peer derive budget exhausted");
        }
        let permit = self
            .work
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "work slots closed")?;
        let index = self.index.clone();
        let aliases = self.aliases.clone();
        let store_path = StorePath::new(path.clone());
        let started = std::time::Instant::now();
        let locks = self.key_locks.clone();
        let fabric = self.fabric.clone();
        let answers = self.answers.clone();
        let registry = aliases.clone();
        let worker_lock = publication.clone();
        let provisions = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            // Keep the new key locked through commit even if the request
            // that started this blocking job is cancelled.
            let _worker_lock = worker_lock;
            aliases
                .admit_with_eviction(
                    &index,
                    nar_hash,
                    store_path,
                    size,
                    &VerificationDeadline(deadline),
                    move |hash, orphan| {
                        answers
                            .lock()
                            .expect("LAN answer cache poisoned")
                            .remove(&hash);
                        let Some(old_key) = orphan else { return };
                        tokio::spawn(async move {
                            let _retirement = retirement;
                            // Never wait on the retired key in the admitting
                            // worker. A newer admission owns any live alias.
                            let _publication = locks.lock(&old_key).await;
                            if registry.state.lock().await.by_nar.contains_key(&old_key) {
                                return;
                            }
                            if let Some(announcer) = fabric.announcer() {
                                let _ = tokio::time::timeout(
                                    LAN_METADATA_TIMEOUT,
                                    announcer.withdraw(&crate::provider_content_key(&old_key)),
                                )
                                .await;
                            }
                        });
                    },
                )
                .map_err(|error| tracing::warn!(%error, "LAN store admission failed"))
                .ok()
        })
        .await
        .map_err(|_| "admission worker panicked")?
        .ok_or("store admission failed")?;
        let verified_ms = started.elapsed().as_millis() as u64;
        self.announce(&provisions)
            .await
            .ok_or("LAN publication failed")?;
        if self.signer.is_some() {
            tracing::info!(
                path = %path_text, size, verified_ms,
                announced_ms = started.elapsed().as_millis() as u64,
                "LAN custom metadata published with verified store supply"
            );
        } else if self.diagnostics {
            println!("LAN verified metadata published path={path_text}");
        }
        if !self
            .remember_alias_answer(hash, &path, nar_hash, size, &bytes)
            .await
        {
            return Err("alias retired during publication");
        }
        Ok(bytes)
    }

    async fn cached_answer(&self, hash: &str) -> Option<Vec<u8>> {
        let signed = self
            .answers
            .lock()
            .expect("LAN answer cache poisoned")
            .get_and_touch(hash)?;
        // Garbage collection can remove the path before the store index notices.
        let exists = match tokio::fs::symlink_metadata(&signed.path).await {
            Ok(_) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            // Decline this lookup without losing the private classification.
            Err(_) => return None,
        };
        // Recheck the exact answer after waiting for a writer. Eviction or
        // replacement during the stat must neither serve a retired binding
        // nor remove a newer one. Keep the same alias -> answer lock order
        // as admission and retirement.
        let mut state = self.aliases.state.lock().await;
        let mut answers = self.answers.lock().expect("LAN answer cache poisoned");
        let (_, current) = answers.entries.get(hash)?;
        if !Arc::ptr_eq(&signed.bytes, &current.bytes) {
            return None;
        }
        if !exists {
            answers.remove(hash);
            return None;
        }
        LanAliases::touch(&mut state, hash);
        drop(answers);
        drop(state);
        Some(signed.bytes.to_vec())
    }

    // An announce or startup path-info query can finish after the alias
    // was evicted. Publish its answer only while that same binding exists.
    async fn remember_alias_answer(
        &self,
        hash: &str,
        path: &std::path::Path,
        nar_hash: NarHashKey,
        size: u64,
        bytes: &[u8],
    ) -> bool {
        let state = self.aliases.state.lock().await;
        if !state.paths.get(hash).is_some_and(|alias| {
            alias.key == nar_hash
                && alias.path.as_path() == path
                && alias.derived.nar_size_uncompressed_nar == size
        }) {
            return false;
        }
        self.remember_answer(hash, path, nar_hash, bytes);
        true
    }

    fn remember_answer(
        &self,
        hash: &str,
        path: &std::path::Path,
        nar_hash: NarHashKey,
        bytes: &[u8],
    ) {
        let mut answers = self.answers.lock().expect("LAN answer cache poisoned");
        answers.insert(
            hash,
            Signed {
                path: path.to_path_buf(),
                nar_hash,
                bytes: bytes.into(),
                store_fingerprint: fabric_libp2p::holdings::store_fingerprint(hash),
                nar_fingerprint: fabric_libp2p::holdings::nar_fingerprint(nar_hash.as_bytes()),
                custom: daemon_core::public_allowlist::prove_public(bytes, &self.upstream_keys)
                    .is_err(),
            },
        );
    }

    /// Keep the store index current, backfill pre-existing valid store paths in the
    /// background (rate-limited, newest-mtime first, stopping at `path_limit` and on
    /// drop), and admit paths that appear while the daemon runs so a holder serves what
    /// it holds without a first slow lookup. A single recovery worker owned by
    /// this task retries persisted aliases that missed the startup deadline.
    pub fn start_store_index(self: &Arc<Self>) -> fabric_libp2p::metadata::LanMetadataServer {
        self.start_store_index_with(KeylessRestart::default())
    }

    pub fn start_store_index_with(
        self: &Arc<Self>,
        restart: KeylessRestart,
    ) -> fabric_libp2p::metadata::LanMetadataServer {
        let source = self.clone();
        fabric_libp2p::metadata::LanMetadataServer::new(tokio::spawn(async move {
            let started = std::time::Instant::now();
            // A failed listing cannot establish absence for any persisted path.
            while let Err(error) = source.rescan_if_changed().await {
                tracing::warn!(%error, "LAN store index build failed");
                tokio::time::sleep(STORE_INDEX_POLL).await;
            }
            let _recovery = source.restore_persisted_aliases(restart).await;
            tracing::info!(
                paths = source.store_len(),
                servable = source.servable_len(),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "LAN store index built"
            );
            source
                .holdings_ready
                .store(true, std::sync::atomic::Ordering::Release);
            // Held for the lifetime of this task: dropping the returned server handle
            // aborts this task, which drops `_startup_admission` and stops the backfill.
            let _startup_admission = source.spawn_admit_preexisting();
            // Keep rescanning while a batch runs. Dropping this task aborts
            // the active batch and its child tasks instead of detaching them.
            let mut batches = tokio::task::JoinSet::new();
            loop {
                tokio::time::sleep(STORE_INDEX_POLL).await;
                if let Err(error) = source.rescan_if_changed().await {
                    tracing::warn!(%error, "LAN store index rescan failed");
                }
                // Admit only once the store is quiet, so verification never competes with a
                // running realise or build (and its dumps do not pin paths a GC is deleting).
                if let Some(Err(error)) = batches.try_join_next() {
                    tracing::warn!(%error, "LAN admission batch failed");
                }
                if batches.is_empty() {
                    let added = source
                        .pending_admission
                        .lock()
                        .expect("pending admission poisoned")
                        .take_if_quiet();
                    if !added.is_empty() {
                        let source = source.clone();
                        batches.spawn(async move { source.admit_new(added).await });
                    }
                }
            }
        }))
    }

    fn spawn_admit_preexisting(self: &Arc<Self>) -> fabric_libp2p::metadata::LanMetadataServer {
        let source = self.clone();
        fabric_libp2p::metadata::LanMetadataServer::new(tokio::spawn(async move {
            source.admit_preexisting().await;
        }))
    }

    /// Pre-existing non-`.drv` store entries not already servable, ordered newest-mtime
    /// first (tie-broken deterministically by filename descending).
    async fn collect_preexisting_candidates(&self) -> Vec<String> {
        let raw: Vec<String> = self.names.with_names(|names| {
            let Some(names) = names else {
                return Vec::new();
            };
            let answers = self.answers.lock().expect("LAN answer cache poisoned");
            names
                .iter()
                .filter(|(hash, entry)| {
                    !entry.name.ends_with(".drv")
                        && !answers.contains_key(hash)
                        && !answers.unresolved.contains(*hash)
                })
                .map(|(_, entry)| entry.name.clone())
                .collect()
        });
        if raw.is_empty() {
            return raw;
        }
        let store_dir = self.store_dir.clone();
        tokio::task::spawn_blocking(move || {
            let mut keyed: Vec<(SystemTime, String)> = raw
                .into_iter()
                .map(|name| {
                    let mtime = std::fs::symlink_metadata(store_dir.join(&name))
                        .and_then(|m| m.modified())
                        .unwrap_or(UNIX_EPOCH);
                    (mtime, name)
                })
                .collect();
            keyed.sort_unstable_by(|a, b| b.cmp(a));
            keyed.into_iter().map(|(_, name)| name).collect()
        })
        .await
        .unwrap_or_default()
    }

    /// Share one deadline across the batch process and every single-path
    /// fallback. Dropping the lookup kills the active Nix child via kill_on_drop.
    /// Missing answers follow the same bounded retry policy as invalid paths.
    async fn lookup_batch(&self, paths: &[String]) -> Vec<(String, serde_json::Value)> {
        match tokio::time::timeout(LAN_METADATA_TIMEOUT, self.path_info.query_many(paths)).await {
            Ok(infos) => infos,
            Err(_) => {
                tracing::warn!(paths = paths.len(), "LAN path-info batch timed out");
                Vec::new()
            }
        }
    }

    /// Rate-limited background admission of store paths that already existed before the
    /// daemon started. Admits newest-mtime first, one path at a time (never using both
    /// work slots so live LAN requests stay unstarved), yields to fresh store arrivals,
    /// and stops once `aliases.len() >= path_limit` so startup backfill never evicts
    /// persisted or newly built paths.
    async fn admit_preexisting(self: &Arc<Self>) {
        if !self.startup_pace.initial_delay.is_zero() {
            tokio::time::sleep(self.startup_pace.initial_delay).await;
        }
        if self.aliases.len() >= self.path_limit {
            return;
        }
        let candidates = self.collect_preexisting_candidates().await;
        if candidates.is_empty() {
            return;
        }
        let started = std::time::Instant::now();
        let total = candidates.len();
        let mut admitted = 0usize;
        let mut skipped = 0usize;
        let mut verify_total = Duration::ZERO;
        let mut next_delay = Duration::ZERO;
        'outer: for chunk in candidates.chunks(PATH_INFO_BATCH) {
            if self.aliases.len() >= self.path_limit {
                break;
            }
            let paths: Vec<String> = chunk
                .iter()
                .map(|name| self.store_dir.join(name).to_string_lossy().into_owned())
                .collect();
            let info_map: HashMap<String, serde_json::Value> =
                self.lookup_batch(&paths).await.into_iter().collect();
            // Iterate in `paths` order (newest-mtime first), not `info_map`'s hash order.
            for path in paths {
                if self.aliases.len() >= self.path_limit {
                    break 'outer;
                }
                let Some(info) = info_map.get(&path) else {
                    skipped += 1;
                    continue;
                };
                let Some(hash) = std::path::Path::new(&path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(indexable_name)
                    .map(str::to_owned)
                else {
                    skipped += 1;
                    continue;
                };
                if !next_delay.is_zero() {
                    tokio::time::sleep(next_delay).await;
                    next_delay = Duration::ZERO;
                }
                // Let freshly built/fetched paths take priority over cold backfill.
                while !self
                    .pending_admission
                    .lock()
                    .expect("pending admission poisoned")
                    .names
                    .is_empty()
                {
                    tokio::time::sleep(STORE_INDEX_POLL).await;
                }
                if self.aliases.len() >= self.path_limit {
                    break 'outer;
                }
                let _path_lock = self.path_locks.lock(&hash).await;
                if self
                    .answers
                    .lock()
                    .expect("LAN answer cache poisoned")
                    .contains_key(&hash)
                {
                    skipped += 1;
                    continue;
                }
                let step_started = std::time::Instant::now();
                match self.admit(&hash, PathBuf::from(&path), info, None).await {
                    Ok(_) => {
                        let step_elapsed = step_started.elapsed();
                        verify_total += step_elapsed;
                        admitted += 1;
                        next_delay = startup_admission_delay(step_elapsed, self.startup_pace);
                    }
                    Err(why) => {
                        tracing::debug!(%path, why, "pre-existing store path not admitted");
                        skipped += 1;
                    }
                }
            }
        }
        tracing::info!(
            candidates = total,
            admitted,
            skipped,
            servable = self.servable_len(),
            verify_total_ms = verify_total.as_millis() as u64,
            elapsed_ms = started.elapsed().as_millis() as u64,
            min_pace_ms = self.startup_pace.min_pace.as_millis() as u64,
            duty_spacing = self.startup_pace.duty_spacing,
            "LAN startup admission of pre-existing store paths finished"
        );
    }

    /// Rescan the store directory if its mtime moved since the last scan and the last scan
    /// is at least [`STORE_RESCAN_SPACING`] of its own duration ago. Single-flight.
    /// Names that appeared are queued for background admission (the first scan queues none).
    async fn rescan_if_changed(&self) -> Result<(), String> {
        let Some(added) = self.names.rescan_if_changed().await? else {
            return Ok(());
        };
        self.prune_answers(&added);
        self.queue_new(added);
        Ok(())
    }

    fn queue_new(&self, added: Vec<String>) {
        let mut pending = self
            .pending_admission
            .lock()
            .expect("pending admission poisoned");
        for name in added {
            pending.enqueue(PendingAdmission::new(name));
        }
    }

    fn store_len(&self) -> usize {
        self.names.len()
    }

    fn servable_len(&self) -> usize {
        self.answers
            .lock()
            .expect("LAN answer cache poisoned")
            .len()
    }

    /// Apply a fresh scan to the answer cache: drop answers for vanished paths, and for
    /// replaced (newly re-appeared) ones so they are re-admitted. Called right after
    /// [`StoreNames::rescan`] replaced the index.
    fn prune_answers(&self, added: &[String]) {
        self.names.with_names(|names| {
            let Some(names) = names else {
                return;
            };
            let mut answers = self.answers.lock().expect("LAN answer cache poisoned");
            answers.retain(|hash, _| names.contains_key(hash));
            for name in added {
                if let Some(hash) = indexable_name(name) {
                    answers.remove(hash);
                }
            }
        });
    }

    /// One deadline for all startup queries. Retry signing independently of
    /// new admissions, even when every registry slot is occupied.
    async fn restore_persisted_aliases(
        self: &Arc<Self>,
        restart: KeylessRestart,
    ) -> Option<fabric_libp2p::metadata::LanMetadataServer> {
        // A store entry can itself be a dangling symlink. Only definite
        // absence permits dropping it from conservative classification.
        let paths = self
            .aliases
            .existing_paths(|path| !matches!(StorePath::try_exists_at(path), Ok(false)))
            .await;
        if tokio::time::timeout(
            LAN_METADATA_TIMEOUT,
            self.sign_persisted_aliases(&paths, restart),
        )
        .await
        .is_err()
        {
            tracing::warn!("LAN persisted metadata exceeded startup deadline");
        }
        let mut pending = paths;
        pending.retain(|path| {
            let Some(hash) = indexed_path_hash(path) else {
                return false;
            };
            let mut answers = self.answers.lock().expect("LAN answer cache poisoned");
            if answers.contains_key(hash) {
                return false;
            }
            answers.unresolved.insert(hash.to_owned());
            answers.revision = answers.revision.wrapping_add(1);
            true
        });
        if pending.is_empty() {
            return None;
        }
        let source = self.clone();
        let worker = tokio::spawn(async move {
            for _ in 1..ADMISSION_ATTEMPTS {
                tokio::time::sleep(STORE_QUIET_BEFORE_ADMISSION).await;
                pending.retain(|path| {
                    let answers = source.answers.lock().expect("LAN answer cache poisoned");
                    indexed_path_hash(path).is_some_and(|hash| answers.unresolved.contains(hash))
                });
                if pending.is_empty() {
                    return;
                }
                source
                    .sign_persisted_aliases(&pending, KeylessRestart::default())
                    .await;
            }
            let remaining = source
                .answers
                .lock()
                .expect("LAN answer cache poisoned")
                .unresolved
                .len();
            if remaining > 0 {
                tracing::warn!(remaining, "LAN persisted signing retries exhausted");
            }
        });
        Some(fabric_libp2p::metadata::LanMetadataServer::new(worker))
    }

    async fn sign_persisted_aliases(&self, paths: &[PathBuf], mut restart: KeylessRestart) {
        for chunk in paths.chunks(PATH_INFO_BATCH) {
            tokio::task::yield_now().await;
            let mut texts = Vec::new();
            for path in chunk {
                if self.signer.is_none()
                    && let Some((key, size, bytes)) =
                        restart.take_verified(path, &self.upstream_keys, &self.relay_keys)
                    && let Some(hash) = indexed_path_hash(path)
                    && self
                        .remember_alias_answer(hash, path, key, size, &bytes)
                        .await
                {
                    continue;
                }
                if let Some(name) = path.to_str() {
                    texts.push(name.to_owned());
                }
            }
            if texts.is_empty() {
                continue;
            }
            for (path, info) in self.lookup_batch(&texts).await {
                let Some(meta) = parse_path_info(&info) else {
                    continue;
                };
                let Some(hash) = indexed_path_hash(std::path::Path::new(&path)) else {
                    continue;
                };
                let Some(bytes) = meta.for_supply(
                    &path,
                    self.signer.as_ref(),
                    &self.upstream_keys,
                    &self.relay_keys,
                ) else {
                    continue;
                };
                self.remember_alias_answer(
                    hash,
                    std::path::Path::new(&path),
                    meta.nar_hash,
                    meta.size,
                    &bytes,
                )
                .await;
            }
        }
    }

    /// Admit newly appeared store paths in the background, two verifications at a time.
    async fn admit_new(self: &Arc<Self>, mut names: Vec<PendingAdmission>) {
        names.retain(|entry| !entry.name.ends_with(".drv"));
        names.sort_unstable_by(|a, b| a.name.cmp(&b.name).then(a.remaining.cmp(&b.remaining)));
        names.dedup_by(|a, b| a.name == b.name);
        if names.is_empty() {
            return;
        }
        let started = std::time::Instant::now();
        let total = names.len();
        let mut not_valid_count = 0;
        let mut outcomes: BTreeMap<&'static str, usize> = BTreeMap::new();
        let mut tasks = tokio::task::JoinSet::new();
        for chunk in names.chunks(PATH_INFO_BATCH) {
            let paths: Vec<String> = chunk
                .iter()
                .map(|entry| {
                    self.store_dir
                        .join(&entry.name)
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            let infos = self.lookup_batch(&paths).await;
            // A path still being written is not valid yet (Nix registers it after its
            // directory appears): queue it again for the next quiet window, a bounded
            // number of times.
            let valid: HashSet<&str> = infos.iter().map(|(path, _)| path.as_str()).collect();
            let not_valid: Vec<PendingAdmission> = chunk
                .iter()
                .zip(&paths)
                .filter(|(_, path)| !valid.contains(path.as_str()))
                .map(|(name, _)| name.clone())
                .collect();
            not_valid_count += not_valid.len();
            self.requeue_not_valid(not_valid);
            for (path, info) in infos {
                let Some(hash) = std::path::Path::new(&path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(indexable_name)
                    .map(str::to_owned)
                else {
                    continue;
                };
                while tasks.len() >= 2 {
                    if let Some(Ok(outcome)) = tasks.join_next().await {
                        *outcomes.entry(outcome).or_insert(0usize) += 1;
                    }
                }
                let source = self.clone();
                tasks.spawn(async move {
                    let _path = source.path_locks.lock(&hash).await;
                    if source
                        .answers
                        .lock()
                        .expect("LAN answer cache poisoned")
                        .contains_key(&hash)
                    {
                        return "already servable";
                    }
                    match source.admit(&hash, PathBuf::from(&path), &info, None).await {
                        Ok(_) => "admitted",
                        Err(why) => {
                            tracing::debug!(%path, why, "store path not admitted");
                            why
                        }
                    }
                });
            }
        }
        while let Some(done) = tasks.join_next().await {
            if let Ok(outcome) = done {
                *outcomes.entry(outcome).or_insert(0usize) += 1;
            }
        }
        tracing::info!(
            total,
            not_valid_yet = not_valid_count,
            ?outcomes,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "LAN background admission of new store paths"
        );
    }

    fn requeue_not_valid(&self, names: Vec<PendingAdmission>) {
        if names.is_empty() {
            return;
        }
        let mut pending = self
            .pending_admission
            .lock()
            .expect("pending admission poisoned");
        for mut entry in names {
            if entry.remaining > 0 {
                entry.remaining -= 1;
                pending.enqueue(entry);
            }
        }
    }

    async fn announce(&self, provisions: &[crate::StoreProvision]) -> Option<()> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
        announce_store_provisions(
            &self.fabric,
            &self.readiness,
            InitialAnnounceConfig {
                identity_seed: self.identity_seed,
                ttl_secs: self.ttl_secs,
                now,
                budget: &self.announce_budget,
            },
            provisions,
            self.lan,
        )
        .await
        .map_err(|_| tracing::warn!("LAN publication failed"))
        .ok()?;
        if self.diagnostics {
            for provision in provisions {
                tracing::debug!(target: "lan_publication", nar_hash = %provision.nar_hash(), "LAN provider published");
            }
        }
        Some(())
    }

    // Renewal is maintenance of admitted registrations, not a new metadata query.
    // The index reuses verified bindings; no fake dump work is charged to peers.
    async fn refresh(&self) {
        let aliases = self.aliases.clone();
        let keys = tokio::task::spawn_blocking(move || aliases.keys())
            .await
            .expect("LAN renewal snapshot failed");
        for key in keys {
            // One publication lifecycle per content identity, even when several
            // admitted output paths have identical NAR bytes.
            let _publication = self.key_locks.lock(&key).await;
            let index = self.index.clone();
            let aliases = self.aliases.clone();
            let ledger = self.ledger.clone();
            let ledger_key = NodeId::from_bytes(
                *Blake3Digest::from_raw_nar(&self.fabric.peer_id().to_bytes()).as_bytes(),
            );
            let permit = match self.work.clone().acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => return,
            };
            let deadline = std::time::Instant::now() + LAN_METADATA_TIMEOUT;
            let refreshed = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                aliases.reconcile(
                    &index,
                    key,
                    &ledger,
                    &ledger_key,
                    &VerificationDeadline(deadline),
                )
            })
            .await;
            match refreshed {
                Ok(Ok(Some(provisions))) => {
                    let _ = tokio::time::timeout(LAN_METADATA_TIMEOUT, self.announce(&provisions))
                        .await;
                }
                Ok(Ok(None)) => {
                    let Some(announcer) = self.fabric.announcer() else {
                        continue;
                    };
                    if matches!(
                        tokio::time::timeout(
                            LAN_METADATA_TIMEOUT,
                            announcer.withdraw(&crate::provider_content_key(&key))
                        )
                        .await,
                        Ok(Ok(_))
                    ) {
                        // A retired alias must not be answered or advertised any more.
                        let aliases = self.aliases.clone();
                        let answers = self.answers.clone();
                        let writer = self.index.clone();
                        let retired = tokio::task::spawn_blocking(move || {
                            let _writer = writer;
                            // Keep publication serialized if the refresh task is cancelled.
                            let _guard = _publication;
                            let group = aliases
                                .blocking_state()
                                .by_nar
                                .get(&key)
                                .cloned()
                                .unwrap_or_default();
                            {
                                let mut cache = answers.lock().expect("LAN answer cache poisoned");
                                for hash in group {
                                    if cache
                                        .entries
                                        .get(hash.as_str())
                                        .is_some_and(|(_, signed)| signed.nar_hash == key)
                                    {
                                        cache.remove(&hash);
                                    }
                                }
                            }
                            aliases.remove_key(key)
                        })
                        .await;
                        if !matches!(retired, Ok(Ok(()))) {
                            tracing::warn!("LAN alias retirement persistence failed");
                        }
                    } else {
                        tracing::warn!("LAN supply withdrawal failed; will retry");
                    }
                }
                _ => tracing::warn!("LAN supply renewal verification failed"),
            }
        }
    }

    pub fn start_refresh(self: &Arc<Self>) -> fabric_libp2p::metadata::LanMetadataServer {
        let source = self.clone();
        fabric_libp2p::metadata::LanMetadataServer::new(tokio::spawn(async move {
            let period = Duration::from_secs((source.ttl_secs / 3).clamp(1, 300));
            let mut interval = tokio::time::interval(period);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                source.refresh().await;
            }
        }))
    }
}

/// The pushed holdings snapshot: every `/nix/store` entry the index knows, admitted or
/// not (the store hash is the filename's 32-char prefix, so the fingerprint needs only
/// the name), plus the admitted paths' nar and custom fingerprints and the store
/// freshness bit. Covering the whole store is what makes a peer's "not held"
/// trustworthy for absence once its store is quiet.
fn local_holdings(
    answers: &AnswerCache,
    store_names: Option<&HashMap<String, StoreEntry>>,
    store_quiet: bool,
) -> fabric_libp2p::holdings::LocalHoldings {
    let mut holdings = fabric_libp2p::holdings::LocalHoldings {
        store_quiet,
        ..Default::default()
    };
    if let Some(names) = store_names {
        for entry in names.values() {
            holdings.store.insert(entry.fingerprint);
        }
        for hash in &answers.unresolved {
            if let Some(entry) = names.get(hash) {
                holdings.custom.insert(entry.fingerprint);
            }
        }
    }
    for signed in answers.values() {
        holdings.store.insert(signed.store_fingerprint);
        holdings.nar.insert(signed.nar_fingerprint);
        if signed.custom {
            holdings.custom.insert(signed.store_fingerprint);
        }
    }
    holdings
}

/// What this node advertises in the LAN holdings exchange: the whole store index
/// (admitted or not) with the admitted paths' nar and custom fingerprints.
impl fabric_libp2p::holdings::HoldingsSource for LocalLanMetadata {
    fn holdings(&self) -> Option<LocalHoldings> {
        self.snapshot().map(|snapshot| (*snapshot).clone())
    }

    fn snapshot(&self) -> Option<Arc<LocalHoldings>> {
        if !self
            .holdings_ready
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return None;
        }
        let revision = self
            .answers
            .lock()
            .expect("LAN answer cache poisoned")
            .revision;
        Some(self.names.snapshot(revision, |store_quiet| {
            // Same lock order as `prune_answers`: the index, then the answers.
            self.names.with_names(|names| {
                let answers = self.answers.lock().expect("LAN answer cache poisoned");
                let mut holdings = local_holdings(&answers, names, store_quiet);
                holdings.nar.extend(&self.static_nars);
                holdings
            })
        }))
    }
}

/// The LAN holdings publisher for a lan-share peer with a serve-able store but NO custom
/// signing key: the full store index (the same `StoreNames` scan the signing publisher
/// pushes) plus the NAR fingerprints of the availability index's provisions - exactly
/// the paths this peer verified, announced and serves through its supply catalog, so a
/// consumer may rewrite a compressed PUBLIC narinfo to raw and fetch the NAR from the
/// LAN (the consumer verifies the bytes against the upstream-signed narinfo's NarHash;
/// the custom key was only ever needed for custom-path narinfos). Custom-path CLAIMS stay
/// with the signing key: this publisher never claims a custom path, so a consumer never
/// skips its upstream on a key-less peer's word.
pub struct StoreBackedHoldings {
    #[cfg(test)]
    snapshot_walks: Mutex<Vec<(usize, Duration)>>,
    names: StoreNames,
    index: Arc<AvailabilityIndex>,
    /// Set once the first store scan finished: before that nothing is pushed (an exact
    /// set would claim absence for paths not yet scanned).
    ready: std::sync::atomic::AtomicBool,
}

impl StoreBackedHoldings {
    /// A publisher over `index` (the serve-able store provisions) and the store at
    /// `store_dir` (the full name index).
    pub fn new(index: Arc<AvailabilityIndex>, store_dir: PathBuf) -> Arc<Self> {
        Arc::new(StoreBackedHoldings {
            #[cfg(test)]
            snapshot_walks: Mutex::default(),
            names: StoreNames::new(store_dir),
            index,
            ready: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Build the first store index, then keep it current (the same poll cadence as the
    /// signing publisher's store index task, minus its background admission, which is
    /// the custom-narinfo signing path a key-less peer must never run).
    pub fn start(self: &Arc<Self>) -> fabric_libp2p::metadata::LanMetadataServer {
        let publisher = self.clone();
        fabric_libp2p::metadata::LanMetadataServer::new(tokio::spawn(async move {
            let started = std::time::Instant::now();
            if let Err(error) = publisher.names.rescan().await {
                tracing::warn!(%error, "LAN store index build failed");
            }
            tracing::info!(
                paths = publisher.names.len(),
                provisions = publisher.index.registered_nar_hashes().len(),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "LAN store index built (key-less publisher)"
            );
            publisher
                .ready
                .store(true, std::sync::atomic::Ordering::Release);
            loop {
                tokio::time::sleep(STORE_INDEX_POLL).await;
                if let Err(error) = publisher.names.rescan_if_changed().await {
                    tracing::warn!(%error, "LAN store index rescan failed");
                }
            }
        }))
    }
}

impl fabric_libp2p::holdings::HoldingsSource for StoreBackedHoldings {
    fn holdings(&self) -> Option<LocalHoldings> {
        self.snapshot().map(|snapshot| (*snapshot).clone())
    }

    fn snapshot(&self) -> Option<Arc<LocalHoldings>> {
        if !self.ready.load(std::sync::atomic::Ordering::Acquire) {
            return None;
        }
        Some(
            self.names
                .snapshot(self.index.registration_revision(), |store_quiet| {
                    let mut holdings = LocalHoldings {
                        store_quiet,
                        ..Default::default()
                    };
                    self.names.with_names(|names| {
                        if let Some(names) = names {
                            #[cfg(test)]
                            let started = std::time::Instant::now();
                            for entry in names.values() {
                                holdings.store.insert(entry.fingerprint);
                            }
                            #[cfg(test)]
                            self.snapshot_walks
                                .lock()
                                .unwrap()
                                .push((names.len(), started.elapsed()));
                        }
                    });
                    for key in self.index.registered_nar_hashes() {
                        holdings
                            .nar
                            .insert(fabric_libp2p::holdings::nar_fingerprint(key.as_bytes()));
                    }
                    // `custom` stays empty: a key-less peer never claims a custom path.
                    holdings
                }),
        )
    }
}

#[async_trait]
impl LanMetadataSource for LocalLanMetadata {
    async fn lookup(&self, peer: PeerId, hash: &str) -> Option<Vec<u8>> {
        tokio::time::timeout(LAN_METADATA_TIMEOUT, self.produce(peer, hash))
            .await
            .ok()
            .flatten()
    }
}

async fn path_info(path: &str) -> Option<serde_json::Value> {
    let value = path_info_json(&[path], MAX_LAN_NARINFO).await?;
    value
        .get(path)
        .cloned()
        .or_else(|| value.as_array()?.first().cloned())
}

/// `nix path-info --json` for several paths in one process: (path, info) per valid path.
/// Nix rejects the whole call if one path is not valid (yet), so then each path is asked
/// alone.
async fn path_info_many(paths: &[&str]) -> Vec<(String, serde_json::Value)> {
    if paths.is_empty() {
        return Vec::new();
    }
    let Some(value) = path_info_json(paths, paths.len() * MAX_LAN_NARINFO).await else {
        if paths.len() == 1 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for path in paths {
            if let Some(info) = path_info(path).await {
                out.push(((*path).to_owned(), info));
            }
        }
        return out;
    };
    match value {
        serde_json::Value::Object(map) => map.into_iter().filter(|(_, v)| !v.is_null()).collect(),
        serde_json::Value::Array(items) => items
            .into_iter()
            .filter_map(|info| Some((info.get("path")?.as_str()?.to_owned(), info)))
            .collect(),
        _ => Vec::new(),
    }
}

async fn path_info_json(paths: &[&str], max_bytes: usize) -> Option<serde_json::Value> {
    let mut child = tokio::process::Command::new("nix")
        .args([
            "--extra-experimental-features",
            "nix-command",
            "path-info",
            "--json",
            "--option",
            "substituters",
            "",
        ])
        .args(paths)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| tracing::warn!(%error, "starting local Nix metadata query failed"))
        .ok()?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()?
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    if bytes.len() > max_bytes {
        return None;
    }
    let status = child
        .wait()
        .await
        .map_err(|error| tracing::warn!(%error, "waiting for local Nix metadata query failed"))
        .ok()?;
    if !status.success() {
        tracing::debug!(%status, "local Nix metadata query declined path");
        return None;
    }
    serde_json::from_slice(&bytes)
        .map_err(|error| tracing::warn!(%error, "invalid local Nix metadata JSON"))
        .ok()
}

#[derive(Clone)]
pub struct LanNarinfoSource {
    pub upstream: Arc<dyn NarinfoSource>,
    pub handle: SwarmHandle,
    pub local: Option<Arc<LocalLanMetadata>>,
    pub keys: TrustedNarKeys,
    /// Only these keys may authorize a response from the configured upstream.
    pub upstream_keys: TrustedNarKeys,
    /// Decline custom paths if every holder is measured below this threshold.
    pub min_peer_bytes_per_s: u64,
}

// Each lookup fans out to a bounded peer page. Hold its slot through the
// lagged-holdings retry and drop all child requests with the caller.
const MAX_LAN_LOOKUPS: usize = 64;
static LAN_LOOKUPS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(MAX_LAN_LOOKUPS);

impl LanNarinfoSource {
    fn validate(&self, bytes: &[u8], hash: &StoreHash) -> Option<Vec<u8>> {
        validate_lan_metadata(bytes, hash, &self.keys)
    }

    /// LAN peers worth asking for `hash`, and the ones skipped: a peer that pushed
    /// holdings is asked only if its set contains the path (a local probe, TASK-335); one
    /// that never pushed (an older node) is asked as before. Down and backed-off peers are
    /// already excluded.
    async fn candidates(&self, hash: &StoreHash) -> (Vec<PeerId>, Vec<PeerId>) {
        self.handle.lan_metadata_candidates_for(hash.as_str()).await
    }

    async fn lookup(&self, hash: &StoreHash, candidates: Vec<PeerId>) -> Option<Vec<u8>> {
        if let Some(local) = &self.local
            && let Some(bytes) = local.lookup(local.fabric.peer_id(), hash.as_str()).await
            && let Some(bytes) = self.validate(&bytes, hash)
        {
            return Some(bytes);
        }
        self.ask_peers(hash, candidates).await
    }

    fn custom_allowed(&self, holders: &[PeerId]) -> bool {
        let stats = peer_fabric::transfer_stats::global();
        custom_bandwidth_allowed(
            self.min_peer_bytes_per_s,
            holders.iter().map(|peer| {
                let node = fabric_libp2p::node_id_of_peer_id(peer)?;
                stats.peer_bytes_per_s(&node.to_hex())
            }),
        )
    }

    async fn custom_lookup(
        &self,
        hash: &StoreHash,
        slots: &tokio::sync::Semaphore,
    ) -> UpstreamResponse {
        let Ok(_slot) = slots.try_acquire() else {
            return delegated_not_found();
        };
        let (candidates, mut skipped) = self.candidates(hash).await;
        if let Some(bytes) = self.lookup(hash, candidates.clone()).await
            && self.custom_allowed(&candidates)
        {
            return lan_response(bytes);
        }
        // An authenticated origin miss may concern a just-built output whose
        // fingerprint has not reached us yet. Ask those peers once, under the
        // same deadline and bandwidth policy as the first group.
        skipped.retain(|peer| !self.handle.peer_not_answering(peer));
        if !skipped.is_empty()
            && self.custom_allowed(&skipped)
            && let Some(bytes) = self.ask_peers(hash, skipped).await
        {
            return lan_response(bytes);
        }
        delegated_not_found()
    }

    /// Ask `peers` concurrently; the first valid LAN-signed answer wins.
    async fn ask_peers(&self, hash: &StoreHash, peers: Vec<PeerId>) -> Option<Vec<u8>> {
        let mut requests = tokio::task::JoinSet::new();
        for peer in peers {
            let handle = self.handle.clone();
            let watch = self.handle.clone();
            let hash = hash.as_str().to_owned();
            requests.spawn(async move {
                // An ask that is still unanswered when its peer turns suspect or down
                // yields nothing: waiting out the request's own timeout for a peer
                // that cannot answer any more was the unreachable-peer stall.
                tokio::select! {
                    answer = handle.fetch_lan_metadata(peer, &hash) => answer,
                    () = async {
                        loop {
                            if watch.peer_not_answering(&peer) {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    } => None,
                }
            });
        }
        while let Some(result) = requests.join_next().await {
            if let Ok(Some(bytes)) = result
                && let Some(bytes) = self.validate(&bytes, hash)
            {
                return Some(bytes);
            }
        }
        None
    }
}

// Keep custom NAR requests local after the required metadata authority check.
fn lan_only_metadata(narinfo: &[u8], lan: &TrustedNarKeys, upstream: &TrustedNarKeys) -> bool {
    daemon_core::public_allowlist::prove_public(narinfo, lan).is_ok()
        && daemon_core::public_allowlist::prove_public(narinfo, upstream).is_err()
}

#[async_trait]
impl NarinfoSource for LanNarinfoSource {
    fn lan_classifier(self: Arc<Self>) -> Option<daemon_core::source::LanClassifier> {
        Some(Arc::new(move |narinfo| {
            lan_only_metadata(narinfo, &self.keys, &self.upstream_keys)
        }))
    }

    async fn fetch(&self, hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
        self.fetch_within(hash, None).await
    }

    fn requires_fresh_authority(&self) -> bool {
        true
    }

    async fn fetch_within(
        &self,
        hash: &StoreHash,
        budget: Option<Duration>,
    ) -> Result<UpstreamResponse, SourceError> {
        if !valid_store_hash(hash.as_str()) {
            return Err(SourceError::Upstream("invalid store hash".into()));
        }
        let started = tokio::time::Instant::now();
        let limit = metadata_limit(budget);
        if limit.is_zero() {
            return Err(metadata_deadline_expired());
        }
        // The authority decides before local answers, holdings, or peers are
        // consulted. Its deadline covers headers, body and signature checks.
        let origin = tokio::time::timeout(limit, self.authoritative_metadata(hash, limit))
            .await
            .map_err(|_| metadata_deadline_expired())??;
        let from_lan = origin.is_none();
        let response = match origin {
            Some(response) => response,
            None => {
                let remaining =
                    metadata_limit(budget.map(|grant| grant.saturating_sub(started.elapsed())));
                if remaining.is_zero() {
                    return Err(metadata_deadline_expired());
                }
                tokio::time::timeout(remaining, self.custom_lookup(hash, &LAN_LOOKUPS))
                    .await
                    .unwrap_or_else(|_| delegated_not_found())
            }
        };
        tracing::debug!(
            target: "narinfo_race",
            elapsed_ms = started.elapsed().as_millis() as u64,
            status = response.status,
            from_lan = from_lan && response.status == 200,
            "NARINFO-RACE"
        );
        Ok(response)
    }
}

fn metadata_deadline_expired() -> SourceError {
    SourceError::Upstream("narinfo deadline expired".into())
}

fn metadata_limit(remaining: Option<Duration>) -> Duration {
    remaining
        .unwrap_or(LAN_METADATA_TIMEOUT)
        .min(LAN_METADATA_TIMEOUT)
}

fn custom_bandwidth_allowed(minimum: u64, rates: impl Iterator<Item = Option<u64>>) -> bool {
    if minimum == 0 {
        return true;
    }
    let mut measured = false;
    for rate in rates {
        if rate.is_none_or(|value| value >= minimum) {
            return true;
        }
        measured = true;
    }
    !measured
}

#[derive(Debug, PartialEq, Eq)]
enum AuthorityAction {
    Verify,
    AskLan,
    Reject,
}

fn authority_action(status: u16, delegated: bool) -> AuthorityAction {
    match (status, delegated) {
        (200, false) => AuthorityAction::Verify,
        (404, false) => AuthorityAction::AskLan,
        _ => AuthorityAction::Reject,
    }
}

// URL is outside the Nix signature. Accept one relative filename only,
// including when the server will turn it into a direct upstream URL.
fn safe_origin_url(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut urls = text.lines().filter_map(|line| line.strip_prefix("URL:"));
    let Some(token) = urls
        .next()
        .and_then(|v| v.trim_start_matches(' ').strip_prefix("nar/"))
    else {
        return false;
    };
    urls.next().is_none()
        && !matches!(token, "" | "." | "..")
        && !token.starts_with("nix-p2p-lan-")
        && token
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_' | b'+'))
}

impl LanNarinfoSource {
    /// Only an explicit, completely received upstream 404 permits LAN fallback.
    async fn authoritative_metadata(
        &self,
        hash: &StoreHash,
        limit: Duration,
    ) -> Result<Option<UpstreamResponse>, SourceError> {
        let mut response = self.upstream.fetch_within(hash, Some(limit)).await?;
        let headers = &response.headers;
        if daemon_core::source::headers_must_fail_closed(headers) {
            return Err(SourceError::Upstream(
                "invalid authority response headers".into(),
            ));
        }
        let action = authority_action(
            response.status,
            headers.contains_key(daemon_core::narinfo_cache::DELEGATED_404),
        );
        if action == AuthorityAction::Reject {
            return Err(SourceError::Upstream(format!(
                "metadata authority returned {}",
                response.status
            )));
        }
        let bytes =
            http_body_util::Limited::new(response.body, daemon_core::source::MAX_NARINFO_BYTES)
                .collect()
                .await
                .map_err(|e| SourceError::Upstream(format!("reading authority response: {e}")))?
                .to_bytes();
        if headers
            .get_all(http::header::CONTENT_LENGTH)
            .iter()
            .any(|header| {
                header.to_str().ok().is_none_or(|value| {
                    value
                        .split(',')
                        .any(|n| n.trim().parse::<usize>().ok() != Some(bytes.len()))
                })
            })
        {
            return Err(SourceError::Upstream(
                "authority body length mismatch".into(),
            ));
        }
        if action == AuthorityAction::AskLan {
            // UpstreamHttp can retain only the prefix of a large error body.
            if bytes.len() >= daemon_core::upstream::MAX_ERROR_BODY {
                return Err(SourceError::Upstream(
                    "possibly truncated authority miss".into(),
                ));
            }
            return Ok(None);
        }
        // The worker retains admission even if the request times out while
        // queued on the blocking pool. Bound retained metadata independently.
        static VERIFICATIONS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
        let permit = VERIFICATIONS
            .acquire()
            .await
            .expect("verification semaphore never closed");
        let keys = self.upstream_keys.clone();
        let requested = hash.clone();
        let bytes = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            (safe_origin_url(&bytes)
                && daemon_core::catalog::parse_correlation(&bytes).is_some()
                && daemon_core::public_allowlist::prove_public(&bytes, &keys)
                    .is_ok_and(|proof| proof.store_hash == requested.as_str()))
            .then_some(bytes)
        })
        .await
        .map_err(|_| SourceError::Upstream("authority verification worker failed".into()))?
        .ok_or_else(|| SourceError::Upstream("invalid authoritative narinfo".into()))?;
        response.body = Full::new(bytes).map_err(|never| match never {}).boxed();
        Ok(Some(response))
    }
}

fn lan_response(bytes: Vec<u8>) -> UpstreamResponse {
    UpstreamResponse {
        status: 200,
        headers: http::HeaderMap::new(),
        body: Full::new(bytes::Bytes::from(bytes))
            .map_err(|never| match never {})
            .boxed(),
        source: None,
    }
}

// LAN availability can change without another upstream publication.
fn delegated_not_found() -> UpstreamResponse {
    let mut response = lan_response(Vec::new());
    response.status = 404;
    response.headers.insert(
        daemon_core::narinfo_cache::DELEGATED_404,
        http::HeaderValue::from_static("1"),
    );
    response
}

fn validate_lan_metadata(bytes: &[u8], hash: &StoreHash, keys: &TrustedNarKeys) -> Option<Vec<u8>> {
    let raw = daemon_core::rewrite::to_raw(bytes).ok()?.body;
    let proof =
        daemon_core::public_allowlist::prove_public_with_output_limit(bytes, keys, raw.len())
            .map_err(|_| tracing::warn!("LAN metadata rejected"))
            .ok()?;
    (proof.store_hash == hash.as_str()).then_some(raw)
}

struct VerificationDeadline(std::time::Instant);
impl daemon_core::availability::CancellationCheck for VerificationDeadline {
    fn is_cancelled(&self) -> bool {
        std::time::Instant::now() >= self.0
    }
}

/// The same durable index used by store-backed payload serving, with an explicit
/// local-output retention bound. It stores metadata/digests, never NAR bodies.
pub struct BoundedLanStore {
    path: PathBuf,
    limit: usize,
    // Static provisions are re-verified from CLI inputs on every start.
    // They never become durable dynamic registrations.
    static_keys: HashSet<NarHashKey>,
    state: Mutex<Option<RegistrationState>>,
    // The availability index can outlive the fabric on a blocking worker.
    // Keep ownership until the last index reference disappears.
    writer: Option<std::fs::File>,
}

impl Drop for BoundedLanStore {
    fn drop(&mut self) {
        // A forked child can still have a duplicate until exec.
        if let Some(file) = &self.writer
            && let Err(error) = file.unlock()
        {
            tracing::warn!(%error, "could not release LAN supply lock before close");
        }
    }
}

#[derive(Default)]
struct RegistrationState {
    journal: journal::Journal,
    entries: HashMap<NarHashKey, PersistedRegistration>,
}

impl BoundedLanStore {
    /// Reserve the physical index capacity for configured static paths.
    /// Seed NARs are served by a separate supplier and use no index slots.
    pub fn dynamic_limit(requested: usize, provisions: usize) -> Result<usize, String> {
        let available = MAX_LAN_SERVABLE_PATHS
            .checked_sub(provisions)
            .ok_or("too many static LAN provisions")?;
        if requested > 0 && available == 0 {
            return Err("static LAN provisions leave no room for dynamic sharing".into());
        }
        Ok(requested.min(available))
    }

    pub fn open_writer_with_provisions(
        path: PathBuf,
        requested: usize,
        static_keys: HashSet<NarHashKey>,
    ) -> Result<Self, String> {
        let limit = Self::dynamic_limit(requested, static_keys.len())?;
        let mut store = Self::open_writer(path, limit)?;
        store.static_keys = static_keys;
        Ok(store)
    }

    /// Before exposing the catalog to the network, recheck the original
    /// signature on each keyless backing. A cached digest alone is insufficient.
    pub async fn revalidate_keyless(
        file: PathBuf,
        index: &AvailabilityIndex,
        upstream: &TrustedNarKeys,
        relay: &TrustedNarKeys,
        excluded: &HashSet<NarHashKey>,
    ) -> Result<KeylessRestart, String> {
        use daemon_core::IndexStore;
        let entries = Self::new(file.clone(), MAX_LAN_SERVABLE_PATHS)
            .load()
            .map_err(|e| e.to_string())?;
        let aliases = LanAliases::open(
            file.with_extension("aliases.json"),
            MAX_LAN_SERVABLE_PATHS,
            &entries,
            excluded,
        )?;
        let paths = aliases.paths_snapshot();
        let mut rejected = Vec::new();
        let mut restart = KeylessRestart::default();
        for chunk in paths.chunks(PATH_INFO_BATCH) {
            let names: Vec<_> = chunk.iter().filter_map(|path| path.to_str()).collect();
            let infos: HashMap<_, _> =
                tokio::time::timeout(LAN_METADATA_TIMEOUT, path_info_many(&names))
                    .await
                    .map_err(|_| "timed out verifying LAN supply authority")?
                    .into_iter()
                    .collect();
            let state = aliases.state.lock().await;
            for path in chunk {
                let name = path.to_str().ok_or("invalid LAN store path")?;
                let hash = indexed_path_hash(path).ok_or("invalid LAN alias")?;
                let alias = state.paths.get(hash).ok_or("missing LAN alias")?;
                if let Some(bytes) = infos
                    .get(name)
                    .and_then(parse_path_info)
                    .filter(|meta| {
                        meta.nar_hash == alias.key
                            && meta.size == alias.derived.nar_size_uncompressed_nar
                    })
                    .and_then(|meta| meta.for_supply(name, None, upstream, relay))
                {
                    restart.retain(path, bytes);
                } else {
                    rejected.push(hash.to_owned());
                }
            }
        }
        let mut state = aliases.state.lock().await;
        if !rejected.is_empty() {
            aliases.commit(
                &mut state,
                rejected.iter().map(|hash| (hash.clone(), None)).collect(),
            )?;
            for hash in rejected {
                state.unlink(&hash);
            }
        }
        for entry in entries {
            if excluded.contains(&entry.key) {
                continue;
            }
            // Orphaned backings and rejected aliases cannot enter the live supplier.
            let authorized = indexed_path_hash(entry.store_path.as_path())
                .and_then(|hash| state.paths.get(hash))
                .is_some_and(|alias| {
                    alias.key == entry.key
                        && alias.path == entry.store_path
                        && Some(alias.derived) == entry.derived
                });
            if !authorized {
                index.unregister(&entry.key).map_err(|e| e.to_string())?;
            }
        }
        Ok(restart)
    }

    /// Reserve the supply files before loading or registering static paths.
    /// The fabric takes its own directory lock later during network startup.
    pub fn open_writer(path: PathBuf, limit: usize) -> Result<Self, String> {
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("creating LAN supply directory: {e}"))?;
        }
        // Lock a stable sibling because compaction replaces the journal inode.
        let lock = path.with_extension("lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&lock)
            .map_err(|e| format!("opening LAN supply lock {}: {e}", lock.display()))?;
        file.try_lock()
            .map_err(|e| format!("acquiring LAN supply lock {}: {e}", lock.display()))?;
        let mut store = Self::new(path, limit);
        store.writer = Some(file);
        Ok(store)
    }

    // The metadata owner re-reads the initial snapshot while its index
    // already holds the writer lock. Only the index writes registrations.
    fn new(path: PathBuf, limit: usize) -> Self {
        Self {
            path,
            limit: limit.min(MAX_LAN_SERVABLE_PATHS),
            static_keys: HashSet::new(),
            state: Mutex::default(),
            writer: None,
        }
    }

    fn change(
        &self,
        state: &mut RegistrationState,
        key: NarHashKey,
        entry: Option<&PersistedRegistration>,
    ) -> Result<(), PersistError> {
        if let Some(e) = entry
            && (key != e.key
                || (state.entries.len() >= self.limit && !state.entries.contains_key(&key)))
        {
            return Err(PersistError(
                "invalid or over-budget LAN registration".into(),
            ));
        }
        let value = entry
            .map(|e| journal::row(e.key, &e.store_path, e.derived))
            .transpose()
            .map_err(PersistError)?;
        let _written = state
            .journal
            .commit(
                &self.path,
                vec![(key.to_string(), value)],
                state.entries.len(),
                || Self::snapshot(state.entries.values()),
            )
            .map_err(PersistError)?;
        #[cfg(test)]
        LAN_INDEX_RECORDS_WRITTEN.with(|n| n.set(n.get() + _written));
        if let Some(e) = entry {
            state.entries.insert(key, e.clone());
        } else {
            state.entries.remove(&key);
        }
        Ok(())
    }

    fn snapshot<'a>(
        entries: impl Iterator<Item = &'a PersistedRegistration>,
    ) -> Result<journal::Changes, String> {
        entries
            .map(|e| {
                Ok((
                    e.key.to_string(),
                    Some(journal::row(e.key, &e.store_path, e.derived)?),
                ))
            })
            .collect()
    }
}
impl daemon_core::IndexStore for BoundedLanStore {
    fn load(&self) -> Result<Vec<PersistedRegistration>, PersistError> {
        let mut guard = self.state.lock().expect("LAN index poisoned");
        let mut state = RegistrationState::default();
        if let Some(bytes) = journal::read(&self.path).map_err(PersistError)? {
            let entries = match state
                .journal
                .replay(&bytes, MAX_LAN_SERVABLE_PATHS)
                .map_err(PersistError)?
            {
                Some(rows) => {
                    if rows.iter().any(|(id, e)| *id != e.key.to_string()) {
                        return Err(PersistError("invalid LAN registration".into()));
                    }
                    rows.into_values().collect()
                }
                // Read old snapshots without writing. The first mutation replaces
                // the legacy file with a complete journal snapshot.
                None => daemon_core::JsonFileStore::new(&self.path).load()?,
            };
            // Older versions journaled static CLI paths too. Strip those
            // bindings before warming the supply catalog, then compact once
            // so removing a CLI provision later cannot resurrect it on disk.
            let mut entries = entries;
            let previous = entries.len();
            entries.retain(|e| !self.static_keys.contains(&e.key));
            if entries.len() > self.limit {
                return Err(PersistError(
                    "LAN supply state exceeds configured path budget".into(),
                ));
            }
            if entries.len() != previous {
                state
                    .journal
                    .replace(
                        &self.path,
                        Self::snapshot(entries.iter()).map_err(PersistError)?,
                    )
                    .map_err(PersistError)?;
            }
            state.entries = entries.into_iter().map(|e| (e.key, e)).collect();
        }
        let entries = state.entries.values().cloned().collect();
        *guard = Some(state);
        Ok(entries)
    }
    fn save_change(
        &self,
        key: NarHashKey,
        entry: Option<&PersistedRegistration>,
    ) -> Option<Result<(), PersistError>> {
        let mut guard = self.state.lock().expect("LAN index poisoned");
        let state = guard.as_mut()?;
        if self.static_keys.contains(&key) {
            return Some(Ok(()));
        }
        Some(self.change(state, key, entry))
    }
    fn save(&self, entries: &[PersistedRegistration]) -> Result<(), PersistError> {
        let mut guard = self.state.lock().expect("LAN index poisoned");
        let entries = entries
            .iter()
            .filter(|e| !self.static_keys.contains(&e.key))
            .collect::<Vec<_>>();
        if entries.len() > self.limit {
            return Err(PersistError("LAN supply path budget exhausted".into()));
        }
        let state = guard.get_or_insert_with(RegistrationState::default);
        state
            .journal
            .replace(
                &self.path,
                Self::snapshot(entries.iter().copied()).map_err(PersistError)?,
            )
            .map_err(PersistError)?;
        #[cfg(test)]
        LAN_INDEX_RECORDS_WRITTEN.with(|n| n.set(n.get() + entries.len()));
        state.entries = entries.into_iter().map(|e| (e.key, e.clone())).collect();
        Ok(())
    }
}

/// When custom sharing is enabled it owns the whole dynamic store leg, so
/// fetched and locally built paths cannot race separate announcement owners.
pub struct LanAfterFetch(pub Arc<LocalLanMetadata>);
impl daemon_core::PostFetchAnnounce for LanAfterFetch {
    /// Index only. Admission (`nix path-info`, dump, sign) is left to the store index's
    /// background admission, which waits for a quiet store: admitting here would poll
    /// `nix path-info` while Nix is still substituting the closure and compete with it for
    /// CPU and the Nix daemon. A LAN peer asking meanwhile is answered on demand by
    /// `produce`.
    fn on_fetched(&self, _: &daemon_core::source::NarHash, path: &str) {
        if let Some(name) = std::path::Path::new(path)
            .file_name()
            .and_then(|v| v.to_str())
        {
            self.0.index_path(name);
            // The early hint can make the next scan see an unchanged entry.
            // Queue it explicitly, still subject to the same quiet period and verification.
            self.0.queue_new(vec![name.to_owned()]);
        }
    }
    fn budget_used(&self) -> Option<u64> {
        Some(self.0.aliases.len() as u64)
    }
}

/// Consuming a LAN-signed output is not permission to share it. With local
/// custom sharing disabled, only upstream-proven paths reach the dynamic index.
pub struct UpstreamOnlyAfterFetch {
    pub inner: Arc<dyn daemon_core::PostFetchAnnounce>,
    pub allowed: Arc<daemon_core::PublicNarAllowlist>,
}
impl daemon_core::PostFetchAnnounce for UpstreamOnlyAfterFetch {
    fn on_fetched(&self, hash: &daemon_core::source::NarHash, path: &str) {
        if hash
            .as_str()
            .parse::<NarHashKey>()
            .is_ok_and(|key| self.allowed.contains(&key))
        {
            self.inner.on_fetched(hash, path);
        }
    }
    fn budget_used(&self) -> Option<u64> {
        self.inner.budget_used()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upstream_status(status: u16) -> Result<UpstreamResponse, SourceError> {
        Ok(UpstreamResponse {
            status,
            headers: http::HeaderMap::new(),
            body: Full::new(bytes::Bytes::from_static(b"upstream"))
                .map_err(|never| match never {})
                .boxed(),
            source: None,
        })
    }

    async fn body(response: Result<UpstreamResponse, SourceError>) -> (u16, Vec<u8>) {
        let response = response.expect("a response");
        let bytes = response.body.collect().await.unwrap().to_bytes().to_vec();
        (response.status, bytes)
    }

    const AUTHORITY_HASH: &str = "00000000000000000000000000000000";

    enum OriginReply {
        Metadata(Vec<u8>),
        PublishedAfterMiss,
        BrokenMiss,
        DelegatedMiss,
        OversizedMiss,
        Status(u16),
        Stalled,
    }

    struct TestAuthority {
        reply: OriginReply,
        requests: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl NarinfoSource for TestAuthority {
        async fn fetch(&self, hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
            let first = {
                let mut requests = self.requests.lock().unwrap();
                requests.push(hash.as_str().to_owned());
                requests.len() == 1
            };
            match &self.reply {
                OriginReply::PublishedAfterMiss if first => upstream_status(404),
                OriginReply::PublishedAfterMiss => Ok(lan_response(origin_metadata(hash.as_str()))),
                OriginReply::DelegatedMiss => Ok(delegated_not_found()),
                OriginReply::OversizedMiss => {
                    let mut response = lan_response(vec![0; daemon_core::upstream::MAX_ERROR_BODY]);
                    response.status = 404;
                    Ok(response)
                }
                OriginReply::BrokenMiss => {
                    let mut response = upstream_status(404)?;
                    response.headers.insert(
                        http::header::CONTENT_LENGTH,
                        http::HeaderValue::from_static("999"),
                    );
                    Ok(response)
                }
                OriginReply::Metadata(bytes) => Ok(lan_response(bytes.clone())),
                OriginReply::Status(status) => upstream_status(*status),
                OriginReply::Stalled => std::future::pending().await,
            }
        }
    }

    fn origin_signer() -> LanSigningKey {
        LanSigningKey {
            name: "cache.example-1".into(),
            key: SigningKey::from_bytes(&[9; 32]),
        }
    }

    fn origin_metadata(hash: &str) -> Vec<u8> {
        origin_signer().sign(
            &format!("/nix/store/{hash}-example"),
            NarHashKey::from_raw_nar(b"official"),
            8,
            &[],
            &[],
        )
    }

    // A trusted producer both claims the path is custom and supplies a valid
    // signature for different bytes. Neither can establish upstream absence.
    async fn authority_fixture(
        seed: u8,
        reply: OriginReply,
    ) -> (
        StartupAdmissionFixture,
        LanNarinfoSource,
        Arc<TestAuthority>,
    ) {
        use fabric_libp2p::holdings::{HoldingsEncoding, HoldingsPublisher, store_fingerprint};
        let name = format!("{AUTHORITY_HASH}-example");
        let fixture = StartupAdmissionFixture::start(
            seed,
            "metadata-authority",
            1,
            StartupAdmissionPace::DEFAULT,
            &[(&name, b"private", Duration::ZERO, true)],
        )
        .await;
        let local = &fixture.metadata;
        let key = NarHashKey::from_raw_nar(b"private");
        let bytes =
            local
                .signer
                .as_ref()
                .unwrap()
                .sign(&format!("/nix/store/{name}"), key, 7, &[], &[]);
        let hash = StoreHash::new(AUTHORITY_HASH);
        let keys =
            TrustedNarKeys::from_lines([local.signer.as_ref().unwrap().public_key()]).unwrap();
        assert!(validate_lan_metadata(&bytes, &hash, &keys).is_some());
        local.remember_answer(AUTHORITY_HASH, &local.store_dir.join(name), key, &bytes);
        let handle = local.fabric.handle().clone();
        let peer = PeerId::random();
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        let item = store_fingerprint(AUTHORITY_HASH);
        publisher.update(LocalHoldings {
            store: [item].into(),
            custom: [item].into(),
            ..Default::default()
        });
        handle.lan_holdings().apply_certified(
            peer,
            publisher.full(),
            &local.signer.as_ref().unwrap().holdings_certificate(peer),
            &[local
                .signer
                .as_ref()
                .unwrap()
                .key
                .verifying_key()
                .to_bytes()],
        );
        assert!(handle.lan_holdings().known_custom_store(AUTHORITY_HASH));
        let origin = Arc::new(TestAuthority {
            reply,
            requests: Mutex::default(),
        });
        let source = LanNarinfoSource {
            upstream: origin.clone(),
            handle,
            local: Some(local.clone()),
            keys,
            upstream_keys: TrustedNarKeys::from_lines([origin_signer().public_key()]).unwrap(),
            min_peer_bytes_per_s: 0,
        };
        (fixture, source, origin)
    }

    async fn lookup_against_authority(
        seed: u8,
        reply: OriginReply,
    ) -> Result<UpstreamResponse, SourceError> {
        let (_fixture, source, origin) = authority_fixture(seed, reply).await;
        let hash = StoreHash::new(AUTHORITY_HASH);
        let response = tokio::time::timeout(
            Duration::from_secs(3),
            source.fetch_within(&hash, Some(Duration::from_secs(1))),
        )
        .await
        .expect("metadata lookup ignored the caller's deadline");
        assert_eq!(
            origin.requests.lock().unwrap().as_slice(),
            [AUTHORITY_HASH],
            "a certified custom claim bypassed the origin check"
        );
        response
    }

    #[tokio::test]
    async fn authority_public_signature_survives_conflicting_trusted_lan_answer() {
        let official = origin_metadata(AUTHORITY_HASH);
        let result = lookup_against_authority(155, OriginReply::Metadata(official.clone())).await;
        assert_eq!(body(result).await, (200, official));
    }

    #[tokio::test]
    async fn security_sec88_shortening_must_not_declassify_private_metadata() {
        let (fixture, source, origin) = authority_fixture(183, OriginReply::Status(404)).await;
        let local = &fixture.metadata;
        let dir = format!("/{}", "s".repeat(1200));
        let name = format!("{AUTHORITY_HASH}-example");
        let refs: Vec<_> = (0..24)
            .map(|i| format!("{dir}/{AUTHORITY_HASH}-ref{i:02}"))
            .collect();
        let key = NarHashKey::from_raw_nar(b"private");
        let signed =
            local
                .signer
                .as_ref()
                .unwrap()
                .sign(&format!("{dir}/{name}"), key, 7, &refs, &[]);
        let padded = String::from_utf8(signed)
            .unwrap()
            .replace("URL: nar/", &format!("URL: nar/{}", "a".repeat(4096)));
        let bytes = padded.as_bytes();
        assert!(daemon_core::public_allowlist::prove_public(bytes, &source.keys).is_ok());
        let raw = daemon_core::rewrite::to_raw(bytes).unwrap().body;
        assert!(daemon_core::public_allowlist::prove_public(&raw, &source.keys).is_err());
        local.remember_answer(AUTHORITY_HASH, &local.store_dir.join(name), key, bytes);
        let hash = StoreHash::new(AUTHORITY_HASH);
        let (status, answer) = body(source.fetch(&hash).await).await;
        assert_eq!(origin.requests.lock().unwrap().len(), 1);
        assert!(
            status == 404
                || (status == 200
                    && lan_only_metadata(&answer, &source.keys, &source.upstream_keys)),
            "a follow-up NAR URL escaped the private routing guard (status {status})"
        );
    }

    #[tokio::test]
    async fn authority_real_404_allows_trusted_custom_metadata() {
        let result = lookup_against_authority(157, OriginReply::Status(404)).await;
        let (status, bytes) = body(result).await;
        assert_eq!(status, 200);
        let signer = LanSigningKey {
            name: "test-lan".into(),
            key: SigningKey::from_bytes(&[0x55; 32]),
        };
        let keys = TrustedNarKeys::from_lines([signer.public_key()]).unwrap();
        let proof = daemon_core::public_allowlist::prove_public(&bytes, &keys).unwrap();
        assert_eq!(proof.store_hash, AUTHORITY_HASH);
        assert_eq!(proof.nar_hash, NarHashKey::from_raw_nar(b"private"));
    }

    async fn assert_authority_failure(seed: u8, reply: OriginReply) {
        if let Ok(response) = lookup_against_authority(seed, reply).await {
            assert!(
                (500..600).contains(&response.status),
                "unexpected status {}",
                response.status
            );
        }
    }

    #[tokio::test]
    async fn authority_mismatched_signed_store_path_fails_closed() {
        let wrong = origin_metadata("11111111111111111111111111111111");
        assert_authority_failure(159, OriginReply::Metadata(wrong)).await;
    }

    #[tokio::test]
    async fn authority_invalid_signature_fails_closed() {
        let mut bad = origin_metadata(AUTHORITY_HASH);
        let pos = bad.windows(8).position(|w| w == b"-example").unwrap();
        bad[pos + 1] = b'x';
        assert_authority_failure(161, OriginReply::Metadata(bad)).await;
    }

    #[tokio::test]
    async fn authority_timeout_cannot_authorize_lan_metadata() {
        assert_authority_failure(163, OriginReply::Stalled).await;
    }

    #[tokio::test]
    async fn authority_outage_cannot_authorize_lan_metadata() {
        assert_authority_failure(165, OriginReply::Status(503)).await;
    }

    #[tokio::test]
    async fn authority_non_authoritative_misses_cannot_admit_custom_metadata() {
        for (seed, reply) in [
            (167, OriginReply::DelegatedMiss),
            (169, OriginReply::BrokenMiss),
            (171, OriginReply::OversizedMiss),
        ] {
            assert_authority_failure(seed, reply).await;
        }
    }

    #[tokio::test]
    async fn authority_cached_custom_answer_cannot_shadow_later_public_metadata() {
        use daemon_core::narinfo_cache::{NarinfoDiskCache, SystemClock};
        let (_fixture, source, origin) =
            authority_fixture(173, OriginReply::PublishedAfterMiss).await;
        let dir = TempDir::new("authority-cache");
        let cache = NarinfoDiskCache::new(
            dir.0.join("metadata"),
            Arc::new(source),
            Arc::new(SystemClock),
        )
        .unwrap();
        let hash = StoreHash::new(AUTHORITY_HASH);
        let (status, private) = body(cache.fetch(&hash).await).await;
        assert_eq!(status, 200);
        assert!(daemon_core::narinfo_cache::is_well_formed_narinfo(&private));
        assert_ne!(private, origin_metadata(AUTHORITY_HASH));
        let installed = dir.0.join("metadata").join(format!("{AUTHORITY_HASH}.nic"));
        tokio::time::timeout(Duration::from_secs(5), async {
            while !installed.is_file() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("custom metadata must reach disk before testing authority precedence");
        assert_eq!(
            body(cache.fetch(&hash).await).await,
            (200, origin_metadata(AUTHORITY_HASH))
        );
        assert_eq!(origin.requests.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn authority_rejects_unsigned_url_substitution_even_with_a_valid_signature() {
        let original = String::from_utf8(origin_metadata(AUTHORITY_HASH)).unwrap();
        let hostile = original.replace("URL: nar/", "URL: https://untrusted.invalid/nar/");
        assert!(
            daemon_core::public_allowlist::prove_public(
                hostile.as_bytes(),
                &TrustedNarKeys::from_lines([origin_signer().public_key()]).unwrap()
            )
            .is_ok()
        );
        assert_authority_failure(175, OriginReply::Metadata(hostile.into_bytes())).await;
        for token in [
            "",
            ".",
            "..",
            "sub/file",
            "%2e%2e",
            "x?y",
            "x#y",
            "nix-p2p-lan-x",
        ] {
            assert!(!safe_origin_url(format!("URL: nar/{token}\n").as_bytes()));
        }
        assert!(!safe_origin_url(b"URL: nar/good\nURL: nar/other\n"));
        assert!(safe_origin_url(b"URL: nar/example.nar.xz\n"));
    }

    #[tokio::test]
    async fn perf41_expired_narinfo_grant_does_not_open_an_upstream_request() {
        let (_fixture, source, origin) = authority_fixture(177, OriginReply::Status(404)).await;
        assert!(
            source
                .fetch_within(&StoreHash::new(AUTHORITY_HASH), Some(Duration::ZERO))
                .await
                .is_err()
        );
        assert!(origin.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn custom_bandwidth_requires_all_holders_to_be_measured_below_minimum_to_decline() {
        for (rates, allowed) in [
            (vec![], true),
            (vec![Some(1), None], true),
            (vec![Some(1), Some(10)], true),
            (vec![Some(1), Some(9)], false),
        ] {
            assert_eq!(custom_bandwidth_allowed(10, rates.into_iter()), allowed);
        }
    }

    /// Hashes the fabric holdings tests also use: two well-formed 32-char store hashes.
    const HELD: &str = "0123456789abcdfghijklmnpqrsvwxyz";
    const LATER: &str = "zyxwvsrqpnmlkjihgfdcba9876543210";

    /// The pushed holdings set covers EVERY indexed store entry, admitted or not: a
    /// never-admitted name (the store index knows it, admission has not run) is in the
    /// set, so a peer's "not held" covers the whole store. The answers-only export
    /// missed it, which is what made absence unprovable.
    #[test]
    fn the_pushed_holdings_cover_every_indexed_store_entry_admitted_or_not() {
        let mut answers = AnswerCache::new(16);
        answers.insert(
            HELD,
            Signed {
                path: PathBuf::from(format!("/nix/store/{HELD}-admitted")),
                nar_hash: NarHashKey::from_sha256_bytes([7; 32]),
                bytes: Arc::from(&b"narinfo"[..]),
                store_fingerprint: fabric_libp2p::holdings::store_fingerprint(HELD),
                nar_fingerprint: 7,
                custom: true,
            },
        );
        let index = HashMap::from([(
            LATER.to_owned(),
            StoreEntry {
                name: format!("{LATER}-never-admitted"),
                ino: 1,
                fingerprint: fabric_libp2p::holdings::store_fingerprint(LATER),
            },
        )]);
        let holdings = local_holdings(&answers, Some(&index), true);
        assert!(
            holdings
                .store
                .contains(&fabric_libp2p::holdings::store_fingerprint(LATER)),
            "a never-admitted store entry must be pushed"
        );
        assert!(
            holdings
                .store
                .contains(&fabric_libp2p::holdings::store_fingerprint(HELD))
        );
        assert!(holdings.nar.contains(&7));
        assert!(
            holdings
                .custom
                .contains(&fabric_libp2p::holdings::store_fingerprint(HELD))
        );
        assert!(holdings.store_quiet);
        // Without the store index the set is the servable map alone - the old,
        // absence-untrustworthy announce.
        assert!(
            !local_holdings(&answers, None, true)
                .store
                .contains(&fabric_libp2p::holdings::store_fingerprint(LATER))
        );
    }

    /// Only the original upstream signature proves public origin. A relay
    /// never turns a forged upstream signature into a trusted LAN answer.
    #[test]
    fn an_upstream_signature_proves_a_lan_answer_public() {
        let lan = LanSigningKey {
            name: "lan".into(),
            key: SigningKey::from_bytes(&[7; 32]),
        };
        let upstream = LanSigningKey {
            name: "cache.example-1".into(),
            key: SigningKey::from_bytes(&[9; 32]),
        };
        let upstream_keys = TrustedNarKeys::from_lines([upstream.public_key()]).unwrap();
        let public = |narinfo: &[u8]| {
            daemon_core::public_allowlist::prove_public(narinfo, &upstream_keys).is_ok()
        };
        let path = "/nix/store/00000000000000000000000000000000-output";
        let hash = NarHashKey::from_raw_nar(b"test");
        let upstream_sig = {
            let narinfo = String::from_utf8(upstream.sign(path, hash, 120, &[], &[])).unwrap();
            let line = narinfo.lines().find(|l| l.starts_with("Sig: ")).unwrap();
            line.trim_start_matches("Sig: ").to_owned()
        };
        assert!(!public(&lan.sign(path, hash, 120, &[], &[])));
        let carried = lan.sign(path, hash, 120, &[], std::slice::from_ref(&upstream_sig));
        assert!(public(&carried));
        let store = StoreHash::new("00000000000000000000000000000000");
        let lan_keys = TrustedNarKeys::from_lines([lan.public_key()]).unwrap();
        assert!(validate_lan_metadata(&carried, &store, &lan_keys).is_none());
        assert!(validate_lan_metadata(&carried, &store, &upstream_keys).is_some());
        let forged = lan.sign(
            path,
            hash,
            120,
            &[],
            &[format!("cache.example-1:{}", "A".repeat(88))],
        );
        assert!(!public(&forged));
        let only_lan =
            validate_lan_metadata(&lan.sign(path, hash, 120, &[], &[]), &store, &lan_keys).unwrap();
        assert!(lan_only_metadata(&only_lan, &lan_keys, &upstream_keys));
        assert!(!lan_only_metadata(&forged, &lan_keys, &upstream_keys));
        assert!(!lan_only_metadata(&carried, &lan_keys, &upstream_keys));
    }

    #[test]
    fn restart_answers_are_bound_to_exact_paths_and_current_authority() {
        let path = "/nix/store/00000000000000000000000000000000-output";
        let other = "/nix/store/00000000000000000000000000000000-renamed";
        let hash = NarHashKey::from_raw_nar(b"x");
        let origin = origin_signer();
        let trusted = TrustedNarKeys::from_lines([origin.public_key()]).unwrap();
        let none = TrustedNarKeys::empty();
        let signed = origin.sign(path, hash, 1, &[], &[]);
        let mut restart = KeylessRestart::default();
        restart.retain(other.as_ref(), signed.clone());
        assert!(
            restart
                .take_verified(other.as_ref(), &trusted, &none)
                .is_none()
        );
        restart.retain(path.as_ref(), signed.clone());
        assert!(restart.take_verified(path.as_ref(), &none, &none).is_none());
        for (upstream, relay) in [(&trusted, &none), (&none, &trusted)] {
            restart.retain(path.as_ref(), signed.clone());
            let (key, size, bytes) = restart
                .take_verified(path.as_ref(), upstream, relay)
                .unwrap();
            assert_eq!((key, size, bytes.as_ref()), (hash, 1, signed.as_slice()));
            assert!(
                restart
                    .take_verified(path.as_ref(), upstream, relay)
                    .is_none()
            );
        }
    }

    #[test]
    fn restart_handoff_bounds_payload_and_entry_count() {
        let mut restart = KeylessRestart::default();
        for n in 0..=KeylessRestart::MAX_ENTRIES {
            restart.retain(format!("path-{n}").as_ref(), vec![1]);
        }
        assert_eq!(restart.answers.len(), KeylessRestart::MAX_ENTRIES);
        let mut restart = KeylessRestart::default();
        restart.retain("full".as_ref(), vec![0; KeylessRestart::MAX_BYTES]);
        restart.retain("extra".as_ref(), vec![1]);
        assert_eq!(restart.answers.len(), 1);
    }

    #[test]
    fn keyless_supply_only_carries_authorized_original_signatures() {
        let path = "/nix/store/00000000000000000000000000000000-output";
        let hash = NarHashKey::from_raw_nar(b"x");
        let origin = origin_signer();
        let builder = LanSigningKey {
            name: "builder".into(),
            key: SigningKey::from_bytes(&[8; 32]),
        };
        let public = TrustedNarKeys::from_lines([origin.public_key()]).unwrap();
        let custom = TrustedNarKeys::from_lines([builder.public_key()]).unwrap();
        let none = TrustedNarKeys::empty();
        let signature = |key: &LanSigningKey| {
            let bytes = key.sign(path, hash, 1, &[], &[]);
            std::str::from_utf8(&bytes)
                .unwrap()
                .lines()
                .find_map(|line| line.strip_prefix("Sig: "))
                .unwrap()
                .to_owned()
        };
        let mut meta = PathMeta {
            nar_hash: hash,
            size: 1,
            refs: vec![],
            sigs: vec![],
        };
        assert!(meta.for_supply(path, None, &public, &custom).is_none());
        meta.sigs.push(signature(&builder));
        assert!(meta.for_supply(path, None, &public, &none).is_none());
        let carried = meta.for_supply(path, None, &public, &custom).unwrap();
        assert_eq!(carried, builder.sign(path, hash, 1, &[], &[]));
        meta.sigs.push(signature(&origin));
        let both = meta.for_supply(path, None, &public, &none).unwrap();
        assert_eq!(both, origin.sign(path, hash, 1, &[], &meta.sigs));
        meta.size += 1;
        assert!(meta.for_supply(path, None, &public, &custom).is_none());
    }

    #[test]
    fn producer_preserves_original_signers_without_endorsing_a_relayed_path() {
        let relay = LanSigningKey {
            name: "relay".into(),
            key: SigningKey::from_bytes(&[17; 32]),
        };
        let path = "/nix/store/00000000000000000000000000000000-output";
        let hash = NarHashKey::from_raw_nar(b"x");
        let fingerprint = format!("1;{path};{hash};1;");
        let originals: Vec<_> = (1..=6u8)
            .map(|seed| {
                // A name collision must not let the relay replace the original key.
                let name = if seed == 2 {
                    "relay".to_owned()
                } else {
                    format!("origin-{seed}")
                };
                let sig = SigningKey::from_bytes(&[seed; 32]).sign(fingerprint.as_bytes());
                let encoded = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
                format!("{name}:{encoded}")
            })
            .collect();
        let relay_keys = TrustedNarKeys::from_lines([relay.public_key()]).unwrap();
        for count in [1, 2, 6] {
            let info = serde_json::json!({
                "narHash": hash.to_string(),
                "narSize": 1,
                "references": [],
                "signatures": &originals[..count],
            });
            let meta = parse_path_info(&info).unwrap();
            let bytes = relay.sign(path, meta.nar_hash, meta.size, &meta.refs, &meta.sigs);
            let actual: Vec<_> = std::str::from_utf8(&bytes)
                .unwrap()
                .lines()
                .filter_map(|line| line.strip_prefix("Sig: ").map(str::to_owned))
                .collect();
            assert_eq!(actual, originals[..count]);
            assert!(daemon_core::public_allowlist::prove_public(&bytes, &relay_keys).is_err());
        }
    }

    #[test]
    fn producer_rejects_malformed_store_signatures_instead_of_signing_as_local() {
        for signatures in [
            serde_json::json!(["missing-separator"]),
            serde_json::json!(["origin:!"]),
            serde_json::json!(["origin:eA=="]),
            serde_json::json!([42]),
            serde_json::json!("origin:signature"),
        ] {
            let info = serde_json::json!({
                "narHash": NarHashKey::from_raw_nar(b"x").to_string(),
                "narSize": 1,
                "references": [],
                "signatures": signatures,
            });
            assert!(parse_path_info(&info).is_none(), "accepted {signatures}");
        }
    }

    #[test]
    fn producer_signs_unsigned_local_outputs() {
        let builder = LanSigningKey {
            name: "builder".into(),
            key: SigningKey::from_bytes(&[18; 32]),
        };
        let keys = TrustedNarKeys::from_lines([builder.public_key()]).unwrap();
        let mut info = serde_json::json!({
            "narHash": NarHashKey::from_raw_nar(b"x").to_string(),
            "narSize": 1,
            "references": [],
        });
        for signatures in [
            None,
            Some(serde_json::Value::Null),
            Some(serde_json::json!([])),
        ] {
            if let Some(value) = signatures {
                info["signatures"] = value;
            }
            let meta = parse_path_info(&info).unwrap();
            let bytes = builder.sign(
                "/nix/store/00000000000000000000000000000000-local",
                meta.nar_hash,
                meta.size,
                &meta.refs,
                &meta.sigs,
            );
            assert!(daemon_core::public_allowlist::prove_public(&bytes, &keys).is_ok());
        }
    }

    /// A large batch must not bypass the per-answer signature size bound.
    #[test]
    fn oversized_store_signatures_are_rejected_without_truncating() {
        let sig = format!(
            "origin:{}",
            base64::engine::general_purpose::STANDARD.encode([1; 64])
        );
        let info = serde_json::json!({
            "narHash": NarHashKey::from_raw_nar(b"x").to_string(),
            "narSize": 1,
            "references": [],
            "signatures": vec![sig.clone(); MAX_LAN_NARINFO / sig.len() + 1],
        });
        assert!(parse_path_info(&info).is_none());
    }

    struct NeverCancelled;
    impl daemon_core::availability::CancellationCheck for NeverCancelled {
        fn is_cancelled(&self) -> bool {
            false
        }
    }

    struct AliasFixture {
        dir: PathBuf,
        first: StorePath,
        second: StorePath,
        bytes: Vec<u8>,
    }
    impl AliasFixture {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "nixp2p-lan-alias-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let first = StorePath::new(dir.join("00000000000000000000000000000000-first"));
            let second = StorePath::new(dir.join("11111111111111111111111111111111-second"));
            let bytes = b"same raw NAR under distinct store path names".to_vec();
            std::fs::write(first.as_path(), &bytes).unwrap();
            std::fs::write(second.as_path(), &bytes).unwrap();
            Self {
                dir,
                first,
                second,
                bytes,
            }
        }
        fn open(&self, limit: usize) -> (AvailabilityIndex, LanAliases) {
            use daemon_core::IndexStore;
            let store = Arc::new(BoundedLanStore::new(self.dir.join("index.json"), limit));
            let legacy = store.load().unwrap();
            let index = AvailabilityIndex::open(
                NodeId::from_bytes([3; 32]),
                Arc::new(daemon_core::RegularFileNarDumper),
                store,
                Arc::new(daemon_core::NullAnnounce),
            )
            .unwrap();
            let aliases = LanAliases::open(
                self.dir.join("index.aliases.json"),
                limit,
                &legacy,
                &HashSet::new(),
            )
            .unwrap();
            (index, aliases)
        }
    }
    impl Drop for AliasFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn perf18_compaction_preserves_live_rows_and_rejects_external_growth() {
        use daemon_core::IndexStore;
        use std::io::Write;
        let fixture = AliasFixture::new();
        let file = fixture.dir.join("compact");
        let store = BoundedLanStore::new(file.clone(), 2);
        let mut registration = PersistedRegistration {
            key: NarHashKey::from_raw_nar(&fixture.bytes),
            store_path: fixture.first.clone(),
            derived: None,
        };
        store.save(std::slice::from_ref(&registration)).unwrap();
        let initial = std::fs::metadata(&file).unwrap().len();
        for i in 0..132 {
            registration.store_path = if i % 2 == 0 {
                fixture.first.clone()
            } else {
                fixture.second.clone()
            };
            store
                .save_change(registration.key, Some(&registration))
                .unwrap()
                .unwrap();
        }
        assert!(std::fs::metadata(&file).unwrap().len() < initial * 5);
        assert_eq!(store.load().unwrap(), vec![registration.clone()]);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(b"[]\n")
            .unwrap();
        let before = std::fs::read(&file).unwrap();
        assert!(store.save_change(registration.key, None).unwrap().is_err());
        assert_eq!(std::fs::read(file).unwrap(), before);
    }

    #[test]
    fn perf18_legacy_and_torn_journals_recover_before_new_commits() {
        use daemon_core::IndexStore;
        use std::io::Write;
        let fixture = AliasFixture::new();
        let key = NarHashKey::from_raw_nar(&fixture.bytes);
        let derived = daemon_core::DerivedNar {
            blake3: Blake3Digest::from_raw_nar(&fixture.bytes),
            nar_size_uncompressed_nar: fixture.bytes.len() as u64,
        };
        let index_file = fixture.dir.join("index.json");
        let alias_file = fixture.dir.join("index.aliases.json");
        daemon_core::JsonFileStore::new(&index_file)
            .save(&[PersistedRegistration {
                key,
                store_path: fixture.first.clone(),
                derived: Some(derived),
            }])
            .unwrap();
        let old = BTreeMap::from([(
            fixture.first.as_path().to_str().unwrap(),
            (
                key.to_string(),
                derived.blake3.to_string(),
                derived.nar_size_uncompressed_nar,
            ),
        )]);
        std::fs::write(&alias_file, serde_json::to_vec(&old).unwrap()).unwrap();
        let (index, aliases) = fixture.open(2);
        assert_eq!(aliases.keys(), HashSet::from([key]));
        aliases
            .admit(
                &index,
                key,
                fixture.second.clone(),
                fixture.bytes.len() as u64,
                &NeverCancelled,
            )
            .unwrap();
        drop((index, aliases));
        for file in [&index_file, &alias_file] {
            std::fs::OpenOptions::new()
                .append(true)
                .open(file)
                .unwrap()
                .write_all(b"[[\"torn")
                .unwrap();
        }
        let (index, aliases) = fixture.open(2);
        assert_eq!(aliases.len(), 2);
        assert_eq!(index.registered_nar_hashes(), vec![key]);
        index.unregister(&key).unwrap();
        aliases.remove_key(key).unwrap();
        drop((index, aliases));
        let (index, aliases) = fixture.open(2);
        assert_eq!(aliases.len(), 0);
        assert!(index.registered_nar_hashes().is_empty());
        std::fs::OpenOptions::new()
            .append(true)
            .open(&alias_file)
            .unwrap()
            .write_all(b"invalid\n")
            .unwrap();
        assert!(LanAliases::open(alias_file, 2, &[], &HashSet::new()).is_err());
    }

    #[test]
    fn perf27_dynamic_cap_accounts_for_static_slots_and_legacy_provisions() {
        use daemon_core::IndexStore;
        assert_eq!(
            BoundedLanStore::dynamic_limit(usize::MAX, 2).unwrap(),
            MAX_LAN_SERVABLE_PATHS - 2
        );
        assert!(BoundedLanStore::dynamic_limit(1, MAX_LAN_SERVABLE_PATHS).is_err());
        let fixture = AliasFixture::new();
        let file = fixture.dir.join("index.json");
        let fixed = NarHashKey::from_raw_nar(&fixture.bytes);
        let old = PersistedRegistration {
            key: fixed,
            store_path: fixture.first.clone(),
            derived: None,
        };
        BoundedLanStore::new(file.clone(), 2)
            .save(std::slice::from_ref(&old))
            .unwrap();
        let mixed =
            BoundedLanStore::open_writer_with_provisions(file.clone(), 1, HashSet::from([fixed]))
                .unwrap();
        assert!(mixed.load().unwrap().is_empty());
        mixed.save(&[old]).unwrap();
        drop(mixed);
        assert!(BoundedLanStore::new(file, 1).load().unwrap().is_empty());
    }

    #[test]
    fn perf27_static_and_dynamic_supply_survive_lru_replacement_and_reopen() {
        use daemon_core::IndexStore;
        let fixture = AliasFixture::new();
        let fixed = NarHashKey::from_raw_nar(&fixture.bytes);
        let excluded = HashSet::from([fixed]);
        let open = || {
            let store = Arc::new(
                BoundedLanStore::open_writer_with_provisions(
                    fixture.dir.join("index.json"),
                    2,
                    excluded.clone(),
                )
                .unwrap(),
            );
            let index = AvailabilityIndex::open(
                NodeId::from_bytes([3; 32]),
                Arc::new(daemon_core::RegularFileNarDumper),
                store.clone(),
                Arc::new(daemon_core::NullAnnounce),
            )
            .unwrap();
            index
                .verify_and_register(
                    fixed,
                    fixture.first.clone(),
                    fixture.bytes.len() as u64,
                    &NeverCancelled,
                )
                .unwrap();
            let aliases = LanAliases::open(
                fixture.dir.join("index.aliases.json"),
                2,
                &store.load().unwrap(),
                &excluded,
            )
            .unwrap();
            (index, aliases)
        };
        let (index, aliases) = open();
        let key = |n: u8| NarHashKey::from_raw_nar(&[n]);
        for n in 1..=3 {
            let path = fixture.dir.join(format!("{n:032}-dynamic"));
            std::fs::write(&path, [n]).unwrap();
            let (_, retired) = aliases
                .admit(&index, key(n), StorePath::new(path), 1, &NeverCancelled)
                .expect("static supply consumed dynamic capacity");
            assert_eq!(retired.map(|(_, k)| k), (n == 3).then_some(Some(key(1))));
        }
        drop((index, aliases));
        let (index, aliases) = open();
        assert_eq!(aliases.keys(), HashSet::from([key(2), key(3)]));
        assert_eq!(
            index
                .registered_nar_hashes()
                .into_iter()
                .collect::<HashSet<_>>(),
            HashSet::from([fixed, key(2), key(3)])
        );
        drop((index, aliases));
        let file = fixture.dir.join("index.aliases.json");
        assert!(LanAliases::open(file.clone(), 1, &[], &excluded).is_err());
        let promoted = HashSet::from([fixed, key(2)]);
        let remaining = LanAliases::open(file.clone(), 1, &[], &promoted).unwrap();
        assert_eq!(remaining.keys(), HashSet::from([key(3)]));
        drop(remaining);
        assert_eq!(
            LanAliases::open(file, 1, &[], &excluded).unwrap().keys(),
            HashSet::from([key(3)])
        );
    }

    #[test]
    fn perf20_full_budget_replacement_avoids_scanning_aliases() {
        const N: usize = 24;
        let mut counts = Vec::new();
        for shared in [false, true] {
            let fixture = AliasFixture::new();
            let (index, aliases) = fixture.open(N);
            for i in 0..2 * N {
                if i == N {
                    LanAliases::touch(&mut aliases.blocking_state(), &format!("{:032}", 0));
                    ALIAS_VISITS.with(|n| n.set(0));
                }
                let bytes = format!("fixture {}", if shared { 0 } else { i });
                let key = NarHashKey::from_raw_nar(bytes.as_bytes());
                let path = fixture.dir.join(format!("{i:032}-output"));
                std::fs::write(&path, bytes.as_bytes()).unwrap();
                let (_, victim) = aliases
                    .admit(
                        &index,
                        key,
                        StorePath::new(path),
                        bytes.len() as u64,
                        &NeverCancelled,
                    )
                    .unwrap();
                if i < N {
                    assert!(victim.is_none());
                } else {
                    let (hash, orphan) = victim.unwrap();
                    assert_eq!(hash, format!("{:032}", (i + 1) % N));
                    assert_eq!(orphan.is_some(), !shared);
                }
            }
            counts.push(ALIAS_VISITS.with(|n| n.get()));
            drop((index, aliases));
            let (index, aliases) = fixture.open(N);
            assert_eq!(
                index.registered_nar_hashes().len(),
                if shared { 1 } else { N }
            );
            let state = aliases.blocking_state();
            assert_eq!(state.paths.len(), N);
            assert_eq!(state.order.len(), N);
            for (hash, alias) in &state.paths {
                assert_eq!(state.order.get(&alias.last_used), Some(hash));
                assert!(state.by_nar[&alias.key].contains(hash));
            }
            for i in N..2 * N {
                assert!(state.paths.contains_key(&format!("{i:032}")));
            }
        }
        assert!(
            counts.iter().all(|&visits| visits <= 8 * N),
            "{N} replacements visited {counts:?} aliases for distinct and shared NARs"
        );
    }

    #[test]
    fn perf18_alias_admission_and_retirement_bound_durable_writes_across_reopen() {
        const COUNT: usize = 32;
        let fixture = AliasFixture::new();
        let (index, aliases) = fixture.open(COUNT);
        let mut paths = Vec::new();
        let mut keys = HashSet::new();
        // Count records written, since replacing a snapshot leaves the final
        // file size unchanged even when every mutation rewrites all entries.
        LAN_INDEX_RECORDS_WRITTEN.with(|n| n.set(0));
        ALIAS_RECORDS_WRITTEN.with(|n| n.set(0));
        ALIAS_COPIES.with(|n| n.set(0));
        for i in 0..COUNT {
            let bytes = format!("alias churn {i}");
            let path = fixture.dir.join(format!("{i:032}-churn"));
            std::fs::write(&path, bytes.as_bytes()).unwrap();
            let key = NarHashKey::from_raw_nar(bytes.as_bytes());
            aliases
                .admit(
                    &index,
                    key,
                    StorePath::new(path.clone()),
                    bytes.len() as u64,
                    &NeverCancelled,
                )
                .unwrap();
            keys.insert(key);
            paths.push((key, path));
        }
        let admissions = ALIAS_RECORDS_WRITTEN.with(|n| n.get());
        let index_admissions = LAN_INDEX_RECORDS_WRITTEN.with(|n| n.get());
        let admission_copies = ALIAS_COPIES.with(|n| n.get());
        drop((index, aliases));
        let (index, aliases) = fixture.open(COUNT);
        assert_eq!(aliases.keys(), keys);
        assert_eq!(
            index
                .registered_nar_hashes()
                .into_iter()
                .collect::<HashSet<_>>(),
            keys
        );
        let ledger = PeerDeriveLedger::new(peer_fabric::DeriveBudget::default());
        let peer = NodeId::from_bytes([4; 32]);
        LAN_INDEX_RECORDS_WRITTEN.with(|n| n.set(0));
        ALIAS_RECORDS_WRITTEN.with(|n| n.set(0));
        ALIAS_COPIES.with(|n| n.set(0));
        for (key, path) in paths {
            std::fs::remove_file(path).unwrap();
            assert!(
                aliases
                    .reconcile(&index, key, &ledger, &peer, &NeverCancelled)
                    .unwrap()
                    .is_none()
            );
            aliases.remove_key(key).unwrap();
        }
        let retirements = ALIAS_RECORDS_WRITTEN.with(|n| n.get());
        let index_retirements = LAN_INDEX_RECORDS_WRITTEN.with(|n| n.get());
        let retirement_copies = ALIAS_COPIES.with(|n| n.get());
        drop((index, aliases));
        let (index, aliases) = fixture.open(COUNT);
        assert!(aliases.keys().is_empty());
        assert!(index.registered_nar_hashes().is_empty());
        // Allow compaction and per-key bookkeeping in both phases.
        assert!(
            (COUNT..=4 * COUNT).contains(&admissions)
                && (COUNT..=4 * COUNT).contains(&retirements)
                && (COUNT..=4 * COUNT).contains(&index_admissions)
                && (COUNT..=4 * COUNT).contains(&index_retirements)
                && admission_copies <= 4 * COUNT
                && retirement_copies <= 4 * COUNT,
            "{COUNT} paths: admissions wrote {admissions} aliases and {index_admissions} registrations, copied {admission_copies} aliases. Retirements wrote {retirements} aliases and {index_retirements} registrations, copied {retirement_copies} aliases."
        );
    }

    #[test]
    fn perf11_unchanged_alias_refresh_visits_and_copies_linear_entries() {
        const COUNT: usize = 16;
        let fixture = AliasFixture::new();
        let (index, aliases) = fixture.open(COUNT);
        for i in 0..COUNT {
            let bytes = format!("warm NAR {i}");
            let path = StorePath::new(fixture.dir.join(format!("{i:032}-warm")));
            std::fs::write(path.as_path(), bytes.as_bytes()).unwrap();
            let key = NarHashKey::from_raw_nar(bytes.as_bytes());
            aliases
                .admit(&index, key, path, bytes.len() as u64, &NeverCancelled)
                .unwrap();
            assert!(
                index
                    .supply_catalog()
                    .probe_record(&Blake3Digest::from_raw_nar(bytes.as_bytes()))
                    .is_some()
            );
        }

        // Measure the registry work in one complete refresh, excluding
        // admission, persistence, network publication and executor scheduling.
        let ledger = PeerDeriveLedger::new(peer_fabric::DeriveBudget::default());
        let peer = NodeId::from_bytes([4; 32]);
        ALIAS_VISITS.with(|n| n.set(0));
        ALIAS_COPIES.with(|n| n.set(0));
        let keys = aliases.keys();
        assert_eq!(keys.len(), COUNT);
        for key in keys {
            let provisions = aliases
                .reconcile(&index, key, &ledger, &peer, &NeverCancelled)
                .unwrap()
                .expect("warm backing must remain available");
            assert_eq!(provisions.len(), 1);
            assert_eq!(provisions[0].nar_hash, key);
        }
        let visits = ALIAS_VISITS.with(|n| n.get());
        let copies = ALIAS_COPIES.with(|n| n.get());
        assert!(
            visits <= 4 * COUNT && copies <= 2 * COUNT,
            "refreshing {COUNT} warm NARs took {visits} alias visits and {copies} alias copies"
        );
    }

    #[tokio::test]
    async fn security_sec41_custom_lookup_releases_its_slot_on_cancellation() {
        let (_fixture, source, _) = authority_fixture(179, OriginReply::Status(404)).await;
        let slots = tokio::sync::Semaphore::new(1);
        let hash = StoreHash::new(AUTHORITY_HASH);
        let _hold = source.local.as_ref().unwrap().aliases.state.lock().await;
        let mut lookup = Box::pin(source.custom_lookup(&hash, &slots));
        tokio::select! {
            biased;
            _ = &mut lookup => panic!("custom lookup completed through a locked alias"),
            _ = tokio::task::yield_now() => {}
        }
        assert_eq!(slots.available_permits(), 0);
        let refused = source.custom_lookup(&hash, &slots).await;
        assert_eq!(refused.status, 404);
        assert!(
            refused
                .headers
                .contains_key(daemon_core::narinfo_cache::DELEGATED_404)
        );
        drop(lookup);
        assert_eq!(slots.available_permits(), 1);
    }

    #[test]
    fn perf13_replacing_a_store_hash_reuses_its_capacity() {
        let fixture = AliasFixture::new();
        let (index, aliases) = fixture.open(1);
        let old = NarHashKey::from_raw_nar(&fixture.bytes);
        aliases
            .admit(
                &index,
                old,
                fixture.first.clone(),
                fixture.bytes.len() as u64,
                &NeverCancelled,
            )
            .unwrap();
        let bytes = b"replaced";
        std::fs::write(fixture.first.as_path(), bytes).unwrap();
        let new = NarHashKey::from_raw_nar(bytes);
        let (_, evicted) = aliases
            .admit(
                &index,
                new,
                fixture.first.clone(),
                bytes.len() as u64,
                &NeverCancelled,
            )
            .expect("replacement should fit");
        assert_eq!(evicted.and_then(|(_, key)| key), Some(old));
        assert_eq!(fixture.open(1).1.keys(), HashSet::from([new]));
    }

    #[test]
    fn alias_refresh_index_changes_only_on_committed_replacement() {
        let fixture = AliasFixture::new();
        let (index, mut aliases) = fixture.open(2);
        let old = NarHashKey::from_raw_nar(&fixture.bytes);
        aliases
            .admit(
                &index,
                old,
                fixture.first.clone(),
                fixture.bytes.len() as u64,
                &NeverCancelled,
            )
            .unwrap();
        let bytes = b"rebuilt output";
        std::fs::write(fixture.first.as_path(), bytes).unwrap();
        let new = NarHashKey::from_raw_nar(bytes);
        // A regular file as the parent directory forces persistence to fail.
        let file = aliases
            .file
            .replace(fixture.first.as_path().join("aliases.json"));
        let replace = |aliases: &LanAliases| {
            aliases.admit(
                &index,
                new,
                fixture.first.clone(),
                bytes.len() as u64,
                &NeverCancelled,
            )
        };
        assert!(replace(&aliases).is_err());
        assert_eq!(aliases.keys(), HashSet::from([old]));
        aliases.file = file;
        replace(&aliases).unwrap();
        assert_eq!(aliases.keys(), HashSet::from([new]));
        assert_eq!(fixture.open(2).1.keys(), aliases.keys());
    }

    #[test]
    fn transient_alias_probe_error_preserves_registration_and_siblings() {
        for with_sibling in [false, true] {
            let fixture = AliasFixture::new();
            let (index, aliases) = fixture.open(2);
            let key = NarHashKey::from_raw_nar(&fixture.bytes);
            let size = fixture.bytes.len() as u64;
            let parent = fixture.dir.join("store");
            std::fs::create_dir(&parent).unwrap();
            let path = StorePath::new(parent.join("00000000000000000000000000000000-output"));
            std::fs::write(path.as_path(), &fixture.bytes).unwrap();
            aliases
                .admit(&index, key, path.clone(), size, &NeverCancelled)
                .unwrap();
            if with_sibling {
                aliases
                    .admit(&index, key, fixture.second.clone(), size, &NeverCancelled)
                    .unwrap();
            }
            let before = aliases.len();
            let ledger = PeerDeriveLedger::new(peer_fabric::DeriveBudget::default());
            let peer = NodeId::from_bytes([4; 32]);
            let reconcile = || aliases.reconcile(&index, key, &ledger, &peer, &NeverCancelled);
            let saved = fixture.dir.join("saved");
            std::fs::rename(&parent, &saved).unwrap();
            std::os::unix::fs::symlink("store", &parent).unwrap();
            assert!(path.try_exists().is_err());
            let result = reconcile();
            std::fs::remove_file(&parent).unwrap();
            std::fs::rename(saved, parent).unwrap();
            assert!(
                !matches!(result, Ok(None)),
                "probe error requested withdrawal"
            );
            assert!(index.registered_nar_hashes().contains(&key));
            assert_eq!(aliases.len(), before, "probe error pruned a live alias");
            assert!(reconcile().unwrap().is_some());
            assert_eq!(ledger.global_bytes_used(), 0, "warm registration lost");
        }
    }

    #[test]
    fn equal_nar_alias_survives_restart_and_gc_of_either_path() {
        // Test both GC orders. Losing the currently selected backing requires a
        // metered replacement dump; losing its sibling requires no dump.
        for remove_current in [true, false] {
            let fixture = AliasFixture::new();
            let key = NarHashKey::from_raw_nar(&fixture.bytes);
            let digest = Blake3Digest::from_raw_nar(&fixture.bytes);
            let size = fixture.bytes.len() as u64;
            let (index, aliases) = fixture.open(2);
            aliases
                .admit(&index, key, fixture.first.clone(), size, &NeverCancelled)
                .unwrap();
            aliases
                .admit(&index, key, fixture.second.clone(), size, &NeverCancelled)
                .unwrap();
            assert_eq!(aliases.len(), 2);
            assert_eq!(aliases.keys().len(), 1);
            assert_eq!(
                index
                    .supply_catalog()
                    .probe_record(&digest)
                    .unwrap()
                    .store_path,
                fixture.second.as_path()
            );
            drop(aliases);
            drop(index);
            // Restore from real on-disk state, without asking for metadata again.
            let (index, aliases) = fixture.open(2);
            assert_eq!(aliases.len(), 2);
            let (removed, surviving) = if remove_current {
                (&fixture.second, &fixture.first)
            } else {
                (&fixture.first, &fixture.second)
            };
            std::fs::remove_file(removed.as_path()).unwrap();
            let ledger = PeerDeriveLedger::new(peer_fabric::DeriveBudget::default());
            let peer = NodeId::from_bytes([4; 32]);
            assert!(
                aliases
                    .reconcile(&index, key, &ledger, &peer, &NeverCancelled)
                    .unwrap()
                    .is_some()
            );
            assert_eq!(aliases.len(), 1);
            assert_eq!(
                index
                    .supply_catalog()
                    .probe_record(&digest)
                    .unwrap()
                    .store_path,
                surviving.as_path()
            );
            assert_eq!(
                index
                    .supply_raw_nar_cancellable(&digest, &NeverCancelled)
                    .unwrap(),
                fixture.bytes
            );
            let expected_work = if remove_current { size } else { 0 };
            assert_eq!(ledger.global_bytes_used(), expected_work);
            // TTL refresh uses the warm binding, with no fictitious work charge.
            assert!(
                aliases
                    .reconcile(&index, key, &ledger, &peer, &NeverCancelled)
                    .unwrap()
                    .is_some()
            );
            assert_eq!(ledger.global_bytes_used(), expected_work);
            drop(aliases);
            drop(index);
            let (index, aliases) = fixture.open(2);
            assert_eq!(aliases.len(), 1);
            assert_eq!(
                index
                    .supply_raw_nar_cancellable(&digest, &NeverCancelled)
                    .unwrap(),
                fixture.bytes
            );
            std::fs::remove_file(surviving.as_path()).unwrap();
            assert!(
                aliases
                    .reconcile(&index, key, &ledger, &peer, &NeverCancelled)
                    .unwrap()
                    .is_none()
            );
            // Keep withdrawal retry state until the announcement owner succeeds.
            assert!(aliases.keys().contains(&key));
            assert!(index.supply_catalog().probe_record(&digest).is_none());
            aliases.remove_key(key).unwrap();
            drop(aliases);
            drop(index);
            assert!(fixture.open(2).1.keys().is_empty());
        }
    }

    #[test]
    fn corrupt_candidate_at_alias_budget_does_not_evict_healthy_backing() {
        let fixture = AliasFixture::new();
        let key = NarHashKey::from_raw_nar(&fixture.bytes);
        let digest = Blake3Digest::from_raw_nar(&fixture.bytes);
        let size = fixture.bytes.len() as u64;
        let (index, aliases) = fixture.open(1);
        aliases
            .admit(&index, key, fixture.first.clone(), size, &NeverCancelled)
            .unwrap();
        // Corrupt bytes under the expected key must fail verification without evicting `first`.
        std::fs::write(fixture.second.as_path(), b"corrupt replacement bytes").unwrap();
        assert!(
            aliases
                .admit(&index, key, fixture.second.clone(), size, &NeverCancelled)
                .is_err()
        );
        assert_eq!(aliases.len(), 1);
        assert_eq!(
            index
                .supply_catalog()
                .probe_record(&digest)
                .unwrap()
                .store_path,
            fixture.first.as_path()
        );
        drop(aliases);
        drop(index);
        assert_eq!(fixture.open(1).1.len(), 1);
    }

    #[test]
    fn alias_budget_evicts_lru_on_valid_admission_and_survives_restart() {
        let fixture = AliasFixture::new();
        let bytes_a = b"distinct payload alpha".to_vec();
        let bytes_b = b"distinct payload beta!".to_vec();
        let bytes_c = b"distinct payload gamma".to_vec();
        let path_a = StorePath::new(fixture.dir.join("00000000000000000000000000000000-alpha"));
        let path_b = StorePath::new(fixture.dir.join("11111111111111111111111111111111-beta"));
        let path_c = StorePath::new(fixture.dir.join("22222222222222222222222222222222-gamma"));
        std::fs::write(path_a.as_path(), &bytes_a).unwrap();
        std::fs::write(path_b.as_path(), &bytes_b).unwrap();
        std::fs::write(path_c.as_path(), &bytes_c).unwrap();
        let key_a = NarHashKey::from_raw_nar(&bytes_a);
        let key_b = NarHashKey::from_raw_nar(&bytes_b);
        let key_c = NarHashKey::from_raw_nar(&bytes_c);
        let digest_a = Blake3Digest::from_raw_nar(&bytes_a);
        let digest_b = Blake3Digest::from_raw_nar(&bytes_b);
        let digest_c = Blake3Digest::from_raw_nar(&bytes_c);

        let (index, aliases) = fixture.open(2);
        let (_, evicted) = aliases
            .admit(
                &index,
                key_a,
                path_a.clone(),
                bytes_a.len() as u64,
                &NeverCancelled,
            )
            .unwrap();
        assert!(evicted.is_none());
        let (_, evicted) = aliases
            .admit(
                &index,
                key_b,
                path_b.clone(),
                bytes_b.len() as u64,
                &NeverCancelled,
            )
            .unwrap();
        assert!(evicted.is_none());
        // Touch `alpha` so `beta` is the least-recently-used entry.
        LanAliases::touch(
            &mut aliases.blocking_state(),
            "00000000000000000000000000000000",
        );

        let (_, evicted) = aliases
            .admit(
                &index,
                key_c,
                path_c.clone(),
                bytes_c.len() as u64,
                &NeverCancelled,
            )
            .unwrap();
        assert_eq!(
            evicted,
            Some(("11111111111111111111111111111111".to_owned(), Some(key_b))),
            "LRU alias beta must be evicted and its orphaned NarHash unregistered"
        );
        assert_eq!(aliases.len(), 2);
        assert!(aliases.keys().contains(&key_a));
        assert!(!aliases.keys().contains(&key_b));
        assert!(aliases.keys().contains(&key_c));
        assert!(index.supply_catalog().probe_record(&digest_a).is_some());
        assert!(index.supply_catalog().probe_record(&digest_b).is_none());
        assert!(index.supply_catalog().probe_record(&digest_c).is_some());

        drop(aliases);
        drop(index);
        let (reopened_index, reopened_aliases) = fixture.open(2);
        assert_eq!(reopened_aliases.len(), 2);
        assert!(reopened_aliases.keys().contains(&key_a));
        assert!(!reopened_aliases.keys().contains(&key_b));
        assert!(reopened_aliases.keys().contains(&key_c));
        assert!(
            reopened_index
                .supply_catalog()
                .probe_record(&digest_a)
                .is_some()
        );
        assert!(
            reopened_index
                .supply_catalog()
                .probe_record(&digest_b)
                .is_none()
        );
        assert!(
            reopened_index
                .supply_catalog()
                .probe_record(&digest_c)
                .is_some()
        );
    }

    fn synth_store_hash(i: usize) -> String {
        const ALPHABET: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";
        let digest = Blake3Digest::from_raw_nar(&(i as u64).to_be_bytes());
        digest.as_bytes()[..32]
            .iter()
            .map(|b| ALPHABET[(*b & 31) as usize] as char)
            .collect()
    }

    /// A node with > 4096 servable paths lists all of them in holdings without dropping,
    /// and when the configured answer limit is reached, deterministic LRU eviction keeps
    /// hot and newly-admitted paths instead of silently dropping every new arrival.
    #[test]
    fn answer_cache_lists_over_4096_servable_paths_and_evicts_lru() {
        const COUNT: usize = 5_000;
        let mut answers = AnswerCache::new(COUNT);
        for i in 0..COUNT {
            let hash = synth_store_hash(i);
            let mut nar_bytes = [0u8; 32];
            nar_bytes[..8].copy_from_slice(&(i as u64).to_be_bytes());
            let nar_hash = NarHashKey::from_sha256_bytes(nar_bytes);
            answers.insert(
                &hash,
                Signed {
                    path: PathBuf::from(format!("/nix/store/{hash}-p{i}")),
                    nar_hash,
                    bytes: Arc::from(&b"narinfo"[..]),
                    store_fingerprint: fabric_libp2p::holdings::store_fingerprint(&hash),
                    nar_fingerprint: fabric_libp2p::holdings::nar_fingerprint(nar_hash.as_bytes()),
                    custom: i % 10 == 0,
                },
            );
        }
        assert_eq!(answers.len(), COUNT);
        let exported = local_holdings(&answers, None, true);
        assert_eq!(exported.store.len(), COUNT);
        assert_eq!(exported.nar.len(), COUNT);
        assert_eq!(exported.custom.len(), COUNT / 10);

        // Deterministic LRU eviction at capacity.
        let mut small = AnswerCache::new(3);
        let make = |h: &str, id: u8| Signed {
            path: PathBuf::from(format!("/nix/store/{h}-x")),
            nar_hash: NarHashKey::from_sha256_bytes([id; 32]),
            bytes: Arc::from(&b"narinfo"[..]),
            store_fingerprint: fabric_libp2p::holdings::store_fingerprint(h),
            nar_fingerprint: u64::from(id),
            custom: false,
        };
        let h0 = synth_store_hash(0);
        let h1 = synth_store_hash(1);
        let h2 = synth_store_hash(2);
        let h3 = synth_store_hash(3);
        assert_eq!(small.insert(&h0, make(&h0, 1)), None);
        assert_eq!(small.insert(&h1, make(&h1, 2)), None);
        assert_eq!(small.insert(&h2, make(&h2, 3)), None);
        // Touch h0 so h1 becomes the LRU victim.
        assert!(small.get_and_touch(&h0).is_some());
        assert_eq!(small.insert(&h3, make(&h3, 4)), Some(h1.clone()));
        assert_eq!(small.len(), 3);
        assert!(small.contains_key(&h0));
        assert!(!small.contains_key(&h1));
        assert!(small.contains_key(&h2));
        assert!(small.contains_key(&h3));
        let exported = local_holdings(&small, None, true);
        assert!(exported.nar.contains(&1));
        assert!(!exported.nar.contains(&2));
        assert!(exported.nar.contains(&3));
        assert!(exported.nar.contains(&4));
    }

    /// BoundedLanStore accepts budgets above 4096 up to MAX_LAN_SERVABLE_PATHS.
    #[test]
    fn bounded_lan_store_accepts_over_4096_paths() {
        use daemon_core::IndexStore;
        let dir = TempDir::new("bounded-over-4096");
        let store = BoundedLanStore::new(dir.0.join("supply.json"), 5_000);
        let entries: Vec<_> = (0..5_000u64)
            .map(|i| {
                let mut nar = [0u8; 32];
                nar[..8].copy_from_slice(&i.to_be_bytes());
                daemon_core::availability::PersistedRegistration {
                    key: NarHashKey::from_sha256_bytes(nar),
                    store_path: StorePath::new(format!(
                        "/nix/store/{}-item-{i}",
                        synth_store_hash(i as usize)
                    )),
                    derived: None,
                }
            })
            .collect();
        store
            .save(&entries)
            .expect("BoundedLanStore must persist > 4096 paths");
        let loaded = store
            .load()
            .expect("BoundedLanStore must reload > 4096 paths");
        assert_eq!(loaded.len(), 5_000);
    }

    #[test]
    fn consuming_a_custom_output_does_not_enable_resharing() {
        use daemon_core::PostFetchAnnounce;
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Counter(AtomicUsize);
        impl PostFetchAnnounce for Counter {
            fn on_fetched(&self, _: &daemon_core::source::NarHash, _: &str) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        let upstream = LanSigningKey {
            name: "upstream".into(),
            key: SigningKey::from_bytes(&[17; 32]),
        };
        let custom = LanSigningKey {
            name: "custom".into(),
            key: SigningKey::from_bytes(&[18; 32]),
        };
        let allowed = Arc::new(daemon_core::PublicNarAllowlist::in_memory(
            TrustedNarKeys::from_lines([upstream.public_key()]).unwrap(),
        ));
        let counter = Arc::new(Counter(AtomicUsize::new(0)));
        let hook = UpstreamOnlyAfterFetch {
            inner: counter.clone(),
            allowed: allowed.clone(),
        };
        let path = "/nix/store/00000000000000000000000000000000-example";
        let requested = StoreHash::new("00000000000000000000000000000000");
        let hash = NarHashKey::from_raw_nar(b"payload");
        let nar_hash = daemon_core::source::NarHash::new(hash.to_string());
        allowed.learn(&requested, &custom.sign(path, hash, 7, &[], &[]));
        hook.on_fetched(&nar_hash, path);
        assert_eq!(counter.0.load(Ordering::Relaxed), 0);
        allowed.learn(&requested, &upstream.sign(path, hash, 7, &[], &[]));
        hook.on_fetched(&nar_hash, path);
        assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn lan_signature_gate_rejects_tampering_wrong_authority_and_wrong_request() {
        let signer = LanSigningKey {
            name: "test-lan".into(),
            key: SigningKey::from_bytes(&[7; 32]),
        };
        let hash = StoreHash::new("00000000000000000000000000000000");
        let keys = TrustedNarKeys::from_lines([signer.public_key()]).unwrap();
        let metadata = signer.sign(
            "/nix/store/00000000000000000000000000000000-output",
            NarHashKey::from_raw_nar(b"test"),
            120,
            &[],
            &[],
        );
        assert!(validate_lan_metadata(&metadata, &hash, &keys).is_some());
        assert!(validate_lan_metadata(&metadata, &hash, &TrustedNarKeys::empty()).is_none());
        let foreign = LanSigningKey {
            name: "test-lan".into(),
            key: SigningKey::from_bytes(&[8; 32]),
        };
        let foreign_keys = TrustedNarKeys::from_lines([foreign.public_key()]).unwrap();
        assert!(validate_lan_metadata(&metadata, &hash, &foreign_keys).is_none());
        let tampered = String::from_utf8(metadata.clone())
            .unwrap()
            .replace("NarSize: 120", "NarSize: 121");
        assert!(validate_lan_metadata(tampered.as_bytes(), &hash, &keys).is_none());
        assert!(
            validate_lan_metadata(
                &metadata,
                &StoreHash::new("11111111111111111111111111111111"),
                &keys
            )
            .is_none()
        );
    }

    #[test]
    fn untrusted_transport_url_cannot_redirect_a_verified_lan_request() {
        let signer = LanSigningKey {
            name: "test-lan".into(),
            key: SigningKey::from_bytes(&[7; 32]),
        };
        let keys = TrustedNarKeys::from_lines([signer.public_key()]).unwrap();
        let metadata = signer.sign(
            "/nix/store/00000000000000000000000000000000-output",
            NarHashKey::from_raw_nar(b"test"),
            120,
            &[],
            &[],
        );
        let text = String::from_utf8(metadata).unwrap();
        let hostile = text
            .lines()
            .map(|line| {
                if line.starts_with("URL:") {
                    "URL: http://attacker.invalid/evil"
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let result = validate_lan_metadata(
            hostile.as_bytes(),
            &StoreHash::new("00000000000000000000000000000000"),
            &keys,
        )
        .unwrap();
        let result = String::from_utf8(result).unwrap();
        assert!(!result.contains("attacker.invalid"));
        assert!(result.contains("URL: nar/"));
    }

    /// A temp directory that removes itself on drop (the scanned "store").
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!(
                "nixp2p-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock after epoch")
                    .as_nanos()
            ));
            std::fs::create_dir(&path).expect("create temp dir");
            TempDir(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn holdings_index() -> Arc<AvailabilityIndex> {
        Arc::new(
            AvailabilityIndex::open(
                NodeId::from_bytes([0x33; 32]),
                Arc::new(daemon_core::MemoryNarDumper::new(b"verified".to_vec())),
                Arc::new(daemon_core::NullStore),
                Arc::new(daemon_core::NullAnnounce),
            )
            .expect("index opens"),
        )
    }

    #[tokio::test]
    async fn security_sec02_saturated_bloom_cannot_suppress_public_fallback() {
        use fabric_libp2p::holdings::{HoldingsMessage, HoldingsSet};
        let official = origin_metadata(AUTHORITY_HASH);
        let (_fixture, source, _) =
            authority_fixture(181, OriginReply::Metadata(official.clone())).await;
        let all = HoldingsSet::Bloom {
            hashes: 1,
            words: vec![u64::MAX],
        };
        let push = HoldingsMessage::Full {
            generation: 1,
            store_quiet: true,
            store: all.clone(),
            custom: all,
            nar: HoldingsSet::Exact(vec![]),
        };
        source.handle.lan_holdings().apply(
            PeerId::random(),
            HoldingsMessage::decode(&push.encode()).unwrap(),
        );
        assert_eq!(
            body(source.fetch(&StoreHash::new(AUTHORITY_HASH)).await).await,
            (200, official)
        );
    }

    #[tokio::test]
    async fn security_sec11_keyless_copy_keeps_custom_classification() {
        check_keyless_privacy(0).await;
    }

    #[tokio::test]
    async fn security_sec60_unsigned_peers_cannot_crowd_out_private_classification() {
        check_keyless_privacy(fabric_libp2p::holdings::MAX_HOLDINGS_PEERS).await;
    }

    async fn check_keyless_privacy(unsigned_first: usize) {
        use fabric_libp2p::holdings::{
            HoldingsEncoding, HoldingsPublisher, HoldingsSource, PeerHoldings, store_fingerprint,
        };
        let hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let store = TempDir::new("mixed-pool");
        std::fs::create_dir(store.0.join(format!("{hash}-private"))).unwrap();
        let keyless = StoreBackedHoldings::new(holdings_index(), store.0.clone());
        keyless.names.rescan().await.unwrap();
        keyless
            .ready
            .store(true, std::sync::atomic::Ordering::Release);
        let copy = keyless.holdings().unwrap();
        let mut original = copy.clone();
        assert!(original.store.contains(&store_fingerprint(hash)));
        original.custom.insert(store_fingerprint(hash));
        let consumer = PeerHoldings::default();
        let signer = LanSigningKey {
            name: "producer".into(),
            key: SigningKey::from_bytes(&[8; 32]),
        };
        let producer = PeerId::random();
        let proof = signer.holdings_certificate(producer);
        let keys = [signer.key.verifying_key().to_bytes()];
        let mut publisher = HoldingsPublisher::new(HoldingsEncoding::Exact);
        publisher.update(copy.clone());
        for _ in 0..unsigned_first {
            assert_ne!(consumer.apply(PeerId::random(), publisher.full()), 0);
        }
        publisher.update(original);
        assert_eq!(
            consumer.apply_certified(PeerId::random(), publisher.full(), &proof, &keys),
            0
        );
        let ack = consumer.apply_certified(producer, publisher.full(), &proof, &keys);
        if unsigned_first == 0 {
            publisher.update(copy);
            assert_ne!(consumer.apply(PeerId::random(), publisher.full()), 0);
        }
        assert!(consumer.known_custom_store(hash));
        assert_ne!(
            ack, 0,
            "producer must be admitted even after unsigned pushes"
        );
    }

    #[test]
    fn perf03_unchanged_publisher_walks_large_store_only_once() {
        use fabric_libp2p::holdings::HoldingsSource;
        let store = TempDir::new("perf03");
        let index = holdings_index();
        let publisher = StoreBackedHoldings::new(index.clone(), store.0.clone());
        // Populate the scanned index directly so this measures snapshot work,
        // not 100k filesystem calls. Timing is diagnostic, never a pass limit.
        let names = (0..100_000u64)
            .map(|ino| {
                let name = format!("{ino:032x}");
                (
                    name.clone(),
                    StoreEntry {
                        name,
                        ino,
                        fingerprint: ino,
                    },
                )
            })
            .collect();
        *publisher.names.names.lock().unwrap() = Some(names);
        publisher
            .ready
            .store(true, std::sync::atomic::Ordering::Release);
        for _ in 0..3 {
            let snapshot = publisher.holdings().expect("ready");
            assert_eq!(snapshot.store.len(), 100_000);
            assert!(snapshot.nar.is_empty());
        }
        let walks = publisher.snapshot_walks.lock().unwrap().clone();
        let nar = NarHashKey::from_raw_nar(b"verified");
        index
            .register(nar, daemon_core::StorePath::new("/nix/store/served"))
            .unwrap();
        assert!(
            publisher
                .holdings()
                .unwrap()
                .nar
                .contains(&fabric_libp2p::holdings::nar_fingerprint(nar.as_bytes()))
        );
        assert_eq!(
            walks.len(),
            1,
            "full store walks (entries, lock-held time): {walks:?}"
        );
    }

    /// A key-less store-backed publisher pushes nothing until its first scan is in
    /// (the starting-node rule: an exact set pushed early would claim absence for paths
    /// it has not scanned yet), then the store index plus its provisions' NAR
    /// fingerprints - and NEVER a custom claim.
    #[tokio::test]
    async fn keyless_holdings_publish_the_store_index_and_provisions_never_custom() {
        use fabric_libp2p::holdings::HoldingsSource;
        let store = TempDir::new("keyless-holdings");
        std::fs::create_dir(store.0.join("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-plain-path"))
            .expect("create a store entry");
        let index = holdings_index();
        let nar = NarHashKey::from_raw_nar(b"verified");
        index
            .register(nar, daemon_core::StorePath::new("/nix/store/served"))
            .expect("register provision");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let publisher = StoreBackedHoldings::new(index.clone(), store.0.clone());
        assert!(
            publisher.holdings().is_none(),
            "nothing is pushed before the first store scan"
        );
        // The publisher's own index task does the first scan; keep its handle alive for
        // the whole test (dropping it aborts the task).
        let _index_task = publisher.start();
        let holdings = loop {
            if let Some(holdings) = publisher.holdings() {
                break holdings;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the first scan never finished"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(
            holdings.store,
            std::iter::once(fabric_libp2p::holdings::store_fingerprint(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            ))
            .collect(),
            "the pushed store set names the whole store index"
        );
        assert_eq!(
            holdings.nar,
            std::iter::once(fabric_libp2p::holdings::nar_fingerprint(nar.as_bytes())).collect(),
            "the pushed nar set names the availability index's provisions"
        );
        assert!(
            holdings.custom.is_empty(),
            "a key-less peer never claims a custom path"
        );
        // A newly fetched + registered provision grows the pushed nar set on the next
        // tick - the exchange's delta push carries it without a rescan.
        let later = NarHashKey::from_sha256_bytes([0x44; 32]);
        index
            .register(later, daemon_core::StorePath::new("/nix/store/later"))
            .expect("register provision");
        let holdings = publisher.holdings().expect("still pushed");
        assert!(
            holdings
                .nar
                .contains(&fabric_libp2p::holdings::nar_fingerprint(later.as_bytes()))
        );
    }

    /// Pure pacing rule: tiny paths pause for `min_pace`, heavy verifications pause for
    /// `verify_elapsed * duty_spacing` (bounding startup CPU to `<= 1/(1 + duty_spacing)`
    /// of one core).
    #[test]
    fn startup_admission_delay_enforces_min_pace_and_duty_cap() {
        let pace = StartupAdmissionPace::DEFAULT;
        assert_eq!(
            startup_admission_delay(Duration::from_millis(5), pace),
            Duration::from_millis(100)
        );
        assert_eq!(
            startup_admission_delay(Duration::from_millis(235), pace),
            Duration::from_millis(705)
        );
        assert_eq!(
            startup_admission_delay(Duration::ZERO, pace),
            Duration::from_millis(100)
        );
    }

    /// Test `PathInfoLookup` backed by a static map of valid store paths.
    struct MapPathInfo {
        entries: HashMap<String, serde_json::Value>,
        queried_order: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl PathInfoLookup for MapPathInfo {
        async fn query_one(&self, path: &str) -> Option<serde_json::Value> {
            self.entries.get(path).cloned()
        }

        async fn query_many(&self, paths: &[String]) -> Vec<(String, serde_json::Value)> {
            self.queried_order
                .lock()
                .unwrap()
                .extend(paths.iter().filter_map(|p| {
                    std::path::Path::new(p)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(str::to_owned)
                }));
            paths
                .iter()
                .filter_map(|p| self.entries.get(p).map(|v| (p.clone(), v.clone())))
                .collect()
        }
    }

    struct StartupAdmissionFixture {
        _bootstrap: Arc<Libp2pFabric>,
        metadata: Arc<LocalLanMetadata>,
        path_info: Arc<MapPathInfo>,
        _store_dir: TempDir,
        _state_dir: TempDir,
    }

    impl StartupAdmissionFixture {
        /// Create a store directory populated BEFORE `LocalLanMetadata` starts, wired
        /// to a real 2-node loopback LAN `Libp2pFabric`.
        async fn start(
            seed: u8,
            scope: &str,
            path_limit: usize,
            pace: StartupAdmissionPace,
            entries: &[(&str, &[u8], Duration, bool)],
        ) -> Self {
            let store_dir = TempDir::new("startup-admit-store");
            let state_dir = TempDir::new("startup-admit-state");
            let now = SystemTime::now();
            let mut info_map = HashMap::new();
            for (name, bytes, age, valid) in entries {
                let full = store_dir.0.join(name);
                std::fs::write(&full, bytes).expect("write store entry");
                let file = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&full)
                    .expect("open store entry for mtime");
                file.set_modified(now.checked_sub(*age).unwrap_or(UNIX_EPOCH))
                    .expect("set mtime");
                if *valid {
                    let key = NarHashKey::from_raw_nar(bytes);
                    info_map.insert(
                        full.to_string_lossy().into_owned(),
                        serde_json::json!({
                            "narHash": key.to_string(),
                            "narSize": bytes.len() as u64,
                            "references": [],
                            "signatures": [],
                        }),
                    );
                }
            }

            let bootstrap = Arc::new(
                Libp2pFabric::start(
                    fabric_libp2p::NodeConfig::new([seed.wrapping_add(1); 32])
                        .with_network_scope(scope)
                        .with_lan_confinement(true)
                        .with_relay_server(false),
                )
                .expect("bootstrap starts"),
            );
            bootstrap
                .handle()
                .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
                .await
                .expect("bootstrap listens");
            let bootstrap_addr = bootstrap
                .handle()
                .listen_addrs()
                .await
                .into_iter()
                .find(|a| {
                    a.iter()
                        .any(|p| matches!(p, fabric_libp2p::Protocol::Tcp(_)))
                })
                .expect("bootstrap TCP addr");

            let provider_seed = [seed; 32];
            let provider_cfg = crate::Libp2pSourceConfig {
                identity_seed: provider_seed,
                network_scope: scope.to_owned(),
                listen: Some("/ip4/127.0.0.1/tcp/0".parse().unwrap()),
                additional_listens: Vec::new(),
                external_addresses: Vec::new(),
                bootstrap: vec![(bootstrap.peer_id(), bootstrap_addr)],
                provider_addrs: Vec::new(),
                discovery_budget: peer_fabric::DiscoveryBudget::default(),
                envelope: peer_fabric::SafetyEnvelope::default(),
                state_dir: None,
                relay_server_enabled: false,
                kad_server: true,
                mdns_enabled: false,
                lan_confinement: true,
            };
            let state_file = state_dir.0.join("lan-custom-supply.json");
            let store = Arc::new(BoundedLanStore::new(state_file.clone(), path_limit));
            let index = Arc::new(
                AvailabilityIndex::open(
                    NodeId::from_bytes(provider_seed),
                    Arc::new(daemon_core::RegularFileNarDumper),
                    store,
                    Arc::new(daemon_core::NullAnnounce),
                )
                .expect("index opens"),
            );
            let supplier: Arc<dyn fabric_libp2p::Libp2pNarSupplier> =
                Arc::new(fabric_libp2p::MemoryNarSupplier::new(std::iter::empty::<
                    Vec<u8>,
                >()));
            let (fabric, _source, _raw_serve, readiness) = crate::build_libp2p_provider_source(
                provider_cfg,
                supplier,
                Arc::new(peer_fabric::AdmitAllPublication),
            )
            .await
            .expect("provider joins loopback LAN");

            let signer = LanSigningKey {
                name: "test-lan".into(),
                key: SigningKey::from_bytes(&[0x55; 32]),
            };
            let path_info = Arc::new(MapPathInfo {
                entries: info_map,
                queried_order: Mutex::new(Vec::new()),
            });
            let metadata = Arc::new(
                LocalLanMetadata::new(LocalLanMetadataConfig {
                    signer: Some(signer),
                    relay_keys: TrustedNarKeys::empty(),
                    diagnostics: false,
                    fabric,
                    readiness,
                    index,
                    lan: LanShare::operator_assembled(),
                    identity_seed: provider_seed,
                    ledger: Arc::new(PeerDeriveLedger::new(peer_fabric::DeriveBudget::default())),
                    serve_budget: ServeBudget::default(),
                    announce_budget: AnnounceBudget::default(),
                    path_limit,
                    store_dir: store_dir.0.clone(),
                    state_file: Some(state_file),
                    ttl_secs: 3600,
                    excluded: HashSet::new(),
                    upstream_keys: TrustedNarKeys::empty(),
                })
                .expect("metadata builds")
                .with_test_hooks(path_info.clone(), pace),
            );
            Self {
                _bootstrap: bootstrap,
                metadata,
                path_info,
                _store_dir: store_dir,
                _state_dir: state_dir,
            }
        }

        fn admitted_hashes_in_order(&self) -> Vec<String> {
            self.metadata
                .answers
                .lock()
                .expect("answers poisoned")
                .ordered_hashes()
        }
    }

    #[derive(Default)]
    struct StalledFirstBatch {
        entered: tokio::sync::Notify,
        sizes: Mutex<Vec<usize>>,
        stall_all: bool,
        recovered: Option<Arc<MapPathInfo>>,
    }

    #[async_trait]
    impl PathInfoLookup for StalledFirstBatch {
        async fn query_one(&self, _: &str) -> Option<serde_json::Value> {
            None
        }

        async fn query_many(&self, paths: &[String]) -> Vec<(String, serde_json::Value)> {
            let first = {
                let mut sizes = self.sizes.lock().unwrap();
                sizes.push(paths.len());
                sizes.len() == 1
            };
            if first || self.stall_all {
                self.entered.notify_one();
                std::future::pending::<()>().await;
            }
            match &self.recovered {
                Some(info) => info.query_many(paths).await,
                None => Vec::new(),
            }
        }
    }

    impl StalledFirstBatch {
        async fn full_registry(
            seed: u8,
            count: usize,
            stall_all: bool,
        ) -> (StartupAdmissionFixture, Arc<Self>) {
            let names: Vec<_> = (0..count).map(|i| format!("{i:032}-persisted")).collect();
            let entries: Vec<_> = names
                .iter()
                .map(|name| (name.as_str(), name.as_bytes(), Duration::ZERO, true))
                .collect();
            let mut fixture = StartupAdmissionFixture::start(
                seed,
                "perf56-full",
                count,
                StartupAdmissionPace::DEFAULT,
                &entries,
            )
            .await;
            let stalled = Arc::new(Self {
                stall_all,
                recovered: Some(fixture.path_info.clone()),
                ..Self::default()
            });
            Arc::get_mut(&mut fixture.metadata).unwrap().path_info = stalled.clone();
            let source = &fixture.metadata;
            for (name, bytes, _, _) in entries {
                source
                    .aliases
                    .admit(
                        &source.index,
                        NarHashKey::from_raw_nar(bytes),
                        StorePath::new(source.store_dir.join(name)),
                        bytes.len() as u64,
                        &NeverCancelled,
                    )
                    .unwrap();
            }
            assert_eq!(source.aliases.len(), source.path_limit);
            (fixture, stalled)
        }

        async fn advance_past_deadline(&self) {
            // Leave real loopback bootstrap and disk setup on the real clock.
            tokio::time::timeout(Duration::from_secs(5), self.entered.notified())
                .await
                .expect("the batch must actually reach the stalled lookup");
            tokio::time::pause();
            tokio::time::advance(LAN_METADATA_TIMEOUT + Duration::from_secs(1)).await;
        }
    }

    #[tokio::test]
    async fn perf56_unresolved_persisted_paths_are_never_advertised_as_public() {
        let (fixture, stalled) = StalledFirstBatch::full_registry(145, 1, true).await;
        assert_private_restart(&fixture.metadata, &stalled).await;
    }

    #[tokio::test]
    async fn perf56_dangling_symlink_alias_stays_private_on_restart() {
        // A second regular entry reaches the stalled lookup even if startup
        // wrongly skips the symlink, so the failure is the missing custom bit.
        let (fixture, stalled) = StalledFirstBatch::full_registry(151, 2, true).await;
        let path = fixture
            .metadata
            .store_dir
            .join("00000000000000000000000000000000-persisted");
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("missing-target", &path).unwrap();
        assert!(StorePath::path_exists(&path));
        assert!(!path.exists());
        assert_private_restart(&fixture.metadata, &stalled).await;
    }

    async fn assert_private_restart(source: &Arc<LocalLanMetadata>, stalled: &StalledFirstBatch) {
        use fabric_libp2p::holdings::{HoldingsSource, store_fingerprint};
        let _index_task = source.start_store_index();
        stalled.advance_past_deadline().await;
        let snapshot = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if let Some(snapshot) = source.snapshot() {
                    break snapshot;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("stalled lookup must still allow a conservative snapshot");
        let hash = store_fingerprint("00000000000000000000000000000000");
        assert!(snapshot.store.contains(&hash));
        assert!(
            snapshot.custom.contains(&hash),
            "unresolved aliases must keep their custom marker during recovery"
        );
    }

    #[tokio::test]
    async fn perf56_full_registry_recovers_persisted_answers_after_a_timeout() {
        use fabric_libp2p::holdings::HoldingsSource;
        let (fixture, stalled) = StalledFirstBatch::full_registry(147, 1, false).await;
        let source = &fixture.metadata;
        let _index_task = source.start_store_index();
        stalled.advance_past_deadline().await;
        tokio::time::timeout(LAN_METADATA_TIMEOUT * 2, async {
            while source.servable_len() != 1 {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("full registry skipped recovery despite path-info becoming available");
        let snapshot = source.snapshot().expect("ready after recovery");
        assert_eq!(snapshot.custom.len(), 1);
        assert_eq!(snapshot.nar.len(), 1);
    }

    #[tokio::test]
    async fn perf56_persisted_chunks_share_a_startup_deadline() {
        use fabric_libp2p::holdings::HoldingsSource;
        let (fixture, stalled) =
            StalledFirstBatch::full_registry(149, PATH_INFO_BATCH + 1, true).await;
        let source = &fixture.metadata;
        let _index_task = source.start_store_index();
        stalled.advance_past_deadline().await;
        tokio::time::timeout(Duration::from_secs(1), async {
            while source.snapshot().is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("each extra chunk extended startup by another path-info timeout");
    }

    #[tokio::test]
    async fn perf56_stalled_persisted_batch_cannot_prevent_holdings_readiness() {
        let name = "00000000000000000000000000000000-persisted";
        let bytes = b"persisted";
        let mut fixture = StartupAdmissionFixture::start(
            141,
            "perf56-restart",
            16,
            StartupAdmissionPace::DEFAULT,
            &[(name, bytes, Duration::ZERO, true)],
        )
        .await;
        let stalled = Arc::new(StalledFirstBatch::default());
        Arc::get_mut(&mut fixture.metadata).unwrap().path_info = stalled.clone();
        let source = &fixture.metadata;
        source
            .aliases
            .admit(
                &source.index,
                NarHashKey::from_raw_nar(bytes),
                StorePath::new(source.store_dir.join(name)),
                bytes.len() as u64,
                &NeverCancelled,
            )
            .unwrap();
        let _index_task = source.start_store_index();
        stalled.advance_past_deadline().await;
        tokio::time::timeout(Duration::from_secs(1), async {
            while !source
                .holdings_ready
                .load(std::sync::atomic::Ordering::Acquire)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("stalled persisted path-info prevented holdings readiness");
        assert_eq!(source.store_len(), 1);
        assert_eq!(source.servable_len(), 0, "no metadata was returned");
    }

    #[tokio::test]
    async fn perf56_stalled_fresh_batch_retries_and_allows_the_next_chunk() {
        let mut fixture = StartupAdmissionFixture::start(
            143,
            "perf56-fresh",
            16,
            StartupAdmissionPace::DEFAULT,
            &[],
        )
        .await;
        let stalled = Arc::new(StalledFirstBatch::default());
        Arc::get_mut(&mut fixture.metadata).unwrap().path_info = stalled.clone();
        let source = fixture.metadata.clone();
        let batch = (0..=PATH_INFO_BATCH)
            .map(|i| PendingAdmission::new(format!("{i:032}-fresh")))
            .collect();
        let admission = tokio::spawn(async move { source.admit_new(batch).await });
        stalled.advance_past_deadline().await;
        tokio::time::timeout(Duration::from_secs(1), admission)
            .await
            .expect("stalled path-info blocked the next admission chunk")
            .unwrap();
        assert_eq!(*stalled.sizes.lock().unwrap(), [PATH_INFO_BATCH, 1]);
        let retries = fixture.metadata.pending_admission.lock().unwrap().drain();
        assert_eq!(retries.len(), PATH_INFO_BATCH + 1);
        assert!(
            retries
                .iter()
                .all(|entry| entry.remaining == ADMISSION_ATTEMPTS - 1)
        );
    }

    async fn committed_eviction_retires_old_answer(cancel: bool) {
        let old = "00000000000000000000000000000000-old";
        let new = "11111111111111111111111111111111-new";
        let fixture = StartupAdmissionFixture::start(
            if cancel { 125 } else { 127 },
            if cancel {
                "cancel-eviction"
            } else {
                "fail-eviction"
            },
            1,
            StartupAdmissionPace::DEFAULT,
            &[
                (old, b"old", Duration::ZERO, true),
                (new, b"new", Duration::ZERO, true),
            ],
        )
        .await;
        let source = &fixture.metadata;
        let admit = |name: &'static str| {
            let source = source.clone();
            let path = source.store_dir.join(name);
            let info = fixture.path_info.entries[path.to_str().unwrap()].clone();
            async move { source.admit(&name[..32], path, &info, None).await }
        };
        let original = admit(old).await.expect("initial publication");
        assert_eq!(fixture.admitted_hashes_in_order(), vec![&old[..32]]);
        let old_key = crate::provider_content_key(&NarHashKey::from_raw_nar(b"old"));
        let next = || source.fabric.next_announce_sequence(&old_key);
        let before = next();
        assert!(before > 1);
        let (committed, wait_commit) = tokio::sync::oneshot::channel();
        let (resume, paused) = std::sync::mpsc::channel();
        *source.aliases.after_commit.lock().unwrap() = Some(Box::new(move || {
            committed.send(()).unwrap();
            paused.recv_timeout(Duration::from_secs(5)).unwrap();
        }));
        let waiter = tokio::spawn(admit(new));
        tokio::time::timeout(Duration::from_secs(5), wait_commit)
            .await
            .unwrap()
            .unwrap();
        let replacement = NarHashKey::from_raw_nar(b"new");
        assert!(
            source
                .aliases
                .state
                .lock()
                .await
                .by_nar
                .contains_key(&replacement)
        );
        assert_eq!(source.aliases.len(), 1);
        if cancel {
            waiter.abort();
            assert!(waiter.await.unwrap_err().is_cancelled());
            resume.send(()).unwrap();
        } else {
            // A concurrent unregister makes the final provision check fail.
            source.index.unregister(&replacement).unwrap();
            resume.send(()).unwrap();
            assert_eq!(waiter.await.unwrap(), Err("store admission failed"));
        }
        let retired = tokio::time::timeout(Duration::from_secs(3), async {
            while !fixture.admitted_hashes_in_order().is_empty() || next() <= before {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(
            retired.is_ok(),
            "committed eviction retained answers {:?} or skipped withdrawal (sequence {before} -> {})",
            fixture.admitted_hashes_in_order(),
            next()
        );
        // A startup path-info lookup that began before the eviction must
        // not reinstall the old answer when it completes.
        assert!(
            !source
                .remember_alias_answer(
                    &old[..32],
                    &source.store_dir.join(old),
                    NarHashKey::from_raw_nar(b"old"),
                    3,
                    &original,
                )
                .await
        );
        assert!(fixture.admitted_hashes_in_order().is_empty());
    }

    #[tokio::test]
    async fn security_sec45_cancelled_waiter_cannot_strand_committed_eviction() {
        committed_eviction_retires_old_answer(true).await;
    }

    #[tokio::test]
    async fn security_sec45_postcommit_error_cannot_strand_committed_eviction() {
        committed_eviction_retires_old_answer(false).await;
    }

    #[tokio::test]
    async fn transient_cached_answer_probe_error_preserves_private_classification() {
        use fabric_libp2p::holdings::store_fingerprint;
        let name = "00000000000000000000000000000000-private";
        let hash = &name[..32];
        let fixture = StartupAdmissionFixture::start(
            153,
            "alias-probe",
            1,
            StartupAdmissionPace::DEFAULT,
            &[(name, b"private", Duration::ZERO, true)],
        )
        .await;
        let source = &fixture.metadata;
        source.rescan_if_changed().await.unwrap();
        let path = source.store_dir.join(name);
        let info = &fixture.path_info.entries[path.to_str().unwrap()];
        let original = source.admit(hash, path.clone(), info, None).await.unwrap();
        let private = || {
            source.names.with_names(|names| {
                local_holdings(&source.answers.lock().unwrap(), names, false)
                    .custom
                    .contains(&store_fingerprint(hash))
            })
        };
        assert!(private());
        // Loop an intermediate component so even lstat fails, regardless of UID.
        let backup = TempDir::new("alias-backup");
        let saved = backup.0.join("saved");
        std::fs::rename(&source.store_dir, &saved).unwrap();
        std::os::unix::fs::symlink(source.store_dir.file_name().unwrap(), &source.store_dir)
            .unwrap();
        assert!(StorePath::try_exists_at(&path).is_err());
        let answer = source.cached_answer(hash).await;
        std::fs::remove_file(&source.store_dir).unwrap();
        std::fs::rename(saved, &source.store_dir).unwrap();
        assert!(answer.is_none(), "unreadable backing must not be served");
        assert!(private(), "probe error declassified a private path");
        assert_eq!(source.cached_answer(hash).await, Some(original));
        std::fs::remove_file(path).unwrap();
        assert!(source.cached_answer(hash).await.is_none());
        assert_eq!(
            source.servable_len(),
            0,
            "confirmed deletion must still prune"
        );
    }

    #[tokio::test]
    async fn perf08_absent_hashes_skip_pruning_until_a_real_rescan() {
        let name = "00000000000000000000000000000000-existing";
        let fixture = StartupAdmissionFixture::start(
            111,
            "prune-unchanged",
            16,
            StartupAdmissionPace::DEFAULT,
            &[(name, b"present", Duration::ZERO, true)],
        )
        .await;
        let source = &fixture.metadata;
        source.rescan_if_changed().await.unwrap();
        let path = source.store_dir.join(name);
        source.remember_answer(
            &name[..32],
            &path,
            NarHashKey::from_raw_nar(b"present"),
            b"fixture",
        );
        let passes = || source.answers.lock().unwrap().prune_passes;
        let before = passes();
        let peer = PeerId::random();
        for i in 1..=8 {
            assert!(source.produce(peer, &format!("{i:032}")).await.is_none());
        }
        let repeated = passes() - before;
        assert_eq!(source.servable_len(), 1);
        // A deletion-only scan also has no additions, yet must prune.
        std::fs::remove_file(path).unwrap();
        *source.names.scan.lock().await = StoreScan::default();
        source.rescan_if_changed().await.unwrap();
        assert_eq!(source.servable_len(), 0);
        assert_eq!(
            repeated, 0,
            "an unchanged directory triggered full answer-cache scans"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn perf22_replacement_defers_admission_without_resetting_retries() {
        let mut queue = AdmissionQueue::default();
        let name = "00000000000000000000000000000000-output".to_string();
        queue.enqueue(PendingAdmission {
            name: name.clone(),
            remaining: 1,
        });
        tokio::time::advance(STORE_QUIET_BEFORE_ADMISSION).await;
        queue.enqueue(PendingAdmission::new(name.clone()));
        assert!(queue.take_if_quiet().is_empty());
        tokio::time::advance(STORE_QUIET_BEFORE_ADMISSION).await;
        let batch = queue.take_if_quiet();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].name, name);
        assert_eq!(batch[0].remaining, 1);
        assert!(queue.take_if_quiet().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn perf26_contended_alias_touch_does_not_stall_unrelated_work() {
        let name = "00000000000000000000000000000000-hot";
        let fixture = StartupAdmissionFixture::start(
            140,
            "contended-alias",
            2,
            StartupAdmissionPace::DEFAULT,
            &[(name, b"hot", Duration::ZERO, true)],
        )
        .await;
        let source = &fixture.metadata;
        let hash = &name[..32];
        let path = source.store_dir.join(name);
        let info = &fixture.path_info.entries[path.to_str().unwrap()];
        let original = source.admit(hash, path, info, None).await.unwrap();
        let aliases = source.aliases.clone();
        let (locked, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            // Simulate a delayed fsync inside the blocking commit worker.
            let _guard = aliases.blocking_state();
            locked.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(2)).is_ok()
        });
        ready.await.unwrap();
        let (answer, ()) = tokio::join!(source.cached_answer(hash), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let _ = release.send(());
        });
        assert!(
            writer.join().unwrap(),
            "alias lock stalled the Tokio heartbeat"
        );
        assert_eq!(answer, Some(original));
    }

    #[tokio::test]
    async fn perf22_fresh_arrivals_are_bounded_before_the_store_goes_quiet() {
        let fixture = StartupAdmissionFixture::start(
            114,
            "bounded-fresh-admission",
            16,
            StartupAdmissionPace::DEFAULT,
            &[],
        )
        .await;
        let source = &fixture.metadata;
        // A rescan reports a replaced inode under the same name as new.
        // Model continuous churn without a two-second quiet window.
        let names = |count: usize| (0..count).map(|i| format!("{i:032}-output")).collect();
        for _ in 0..17 {
            source.queue_new(names(1024));
        }
        let repeated = source.pending_admission.lock().unwrap().names.len();
        source.queue_new(names(MAX_ADMISSION_ATTEMPT_ENTRIES + PATH_INFO_BATCH));
        let unique = source.pending_admission.lock().unwrap().names.len();
        assert!(
            repeated == 1024 && unique <= MAX_ADMISSION_ATTEMPT_ENTRIES,
            "1024 paths left {repeated} pending, then an oversized rescan left {unique}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn perf24_persisted_path_checks_leave_the_executor_free() {
        let fixture = AliasFixture::new();
        let (index, aliases) = fixture.open(2);
        aliases
            .admit(
                &index,
                NarHashKey::from_raw_nar(&fixture.bytes),
                fixture.first.clone(),
                fixture.bytes.len() as u64,
                &NeverCancelled,
            )
            .unwrap();
        let aliases = Arc::new(aliases);
        let executor = std::thread::current().id();
        let (entered, observed) = tokio::sync::oneshot::channel();
        let mut entered = Some(entered);
        let (resume, wait) = std::sync::mpsc::channel();
        let probes = aliases.existing_paths(move |path| {
            let worker = std::thread::current().id();
            entered.take().unwrap().send(worker).unwrap();
            // Avoid hanging the red case when this runs on the sole executor.
            if worker != executor {
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            path.exists()
        });
        let (paths, worker) = tokio::join!(probes, async {
            let worker = observed.await.unwrap();
            let _ = resume.send(());
            worker
        });
        assert_eq!(paths, vec![fixture.first.as_path().to_path_buf()]);
        assert_ne!(worker, executor, "synchronous path checks ran on Tokio");
    }

    #[tokio::test]
    async fn perf09_oversubscribed_invalid_paths_exhaust_their_retry_budget() {
        let fixture = StartupAdmissionFixture::start(
            113,
            "bounded-invalid-retries",
            16,
            StartupAdmissionPace::DEFAULT,
            &[],
        )
        .await;
        let source = &fixture.metadata;
        // More than one full tracking table, arriving in ordinary path-info batches.
        let mut batch: Vec<_> = (0..MAX_ADMISSION_ATTEMPT_ENTRIES + PATH_INFO_BATCH)
            .map(|i| PendingAdmission::new(format!("{i:032}-disappeared")))
            .collect();
        for round in 0..=ADMISSION_ATTEMPTS {
            source.admit_new(batch).await;
            batch = source.pending_admission.lock().unwrap().drain();
            assert!(batch.len() <= MAX_ADMISSION_ATTEMPT_ENTRIES);
            if round == 0 {
                assert!(!batch.is_empty(), "transient failures must get a retry");
            }
        }
        assert!(
            batch.is_empty(),
            "{} expired names are still queued",
            batch.len()
        );
    }

    /// Valid store paths already present in the store directory BEFORE `LocalLanMetadata`
    /// starts are admitted in the background without any LAN request, newest-mtime first,
    /// sequentially (concurrency 1), rate-limited, and listed in LAN holdings. Invalid
    /// entries and `.drv` files are skipped.
    #[tokio::test]
    async fn preexisting_store_paths_are_admitted_in_background_newest_first_without_lan_request() {
        use fabric_libp2p::holdings::HoldingsSource;
        let oldest = (
            "00000000000000000000000000000000-oldest",
            b"oldest-nar-bytes".as_slice(),
        );
        let middle = (
            "11111111111111111111111111111111-middle",
            b"middle-nar-bytes".as_slice(),
        );
        let newest = (
            "22222222222222222222222222222222-newest",
            b"newest-nar-bytes".as_slice(),
        );
        let drv = (
            "33333333333333333333333333333333-skip.drv",
            b"drv-ignored".as_slice(),
        );
        let invalid = (
            "44444444444444444444444444444444-invalid",
            b"not-in-nix-db".as_slice(),
        );

        let pace = StartupAdmissionPace {
            initial_delay: Duration::ZERO,
            min_pace: Duration::from_millis(40),
            duty_spacing: 0,
        };
        let fixture = StartupAdmissionFixture::start(
            91,
            "startup-admit-order",
            16,
            pace,
            &[
                (oldest.0, oldest.1, Duration::from_secs(300), true),
                (middle.0, middle.1, Duration::from_secs(60), true),
                (newest.0, newest.1, Duration::from_secs(5), true),
                (drv.0, drv.1, Duration::from_secs(1), true),
                (invalid.0, invalid.1, Duration::from_secs(2), false),
            ],
        )
        .await;

        let started = std::time::Instant::now();
        let _index_task = fixture.metadata.start_store_index();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while fixture.metadata.servable_len() < 3 {
            assert!(
                std::time::Instant::now() < deadline,
                "pre-existing store paths were not admitted in background; servable={}",
                fixture.metadata.servable_len()
            );
            // At least one of the two work slots stays available for live LAN requests.
            assert!(fixture.metadata.work.available_permits() >= 1);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let elapsed = started.elapsed();

        // 3 paths => 2 inter-path sleeps of at least 40 ms each.
        assert!(
            elapsed >= Duration::from_millis(75),
            "startup admission must honour min_pace; elapsed={elapsed:?}"
        );
        assert_eq!(
            *fixture.path_info.queried_order.lock().unwrap(),
            vec![
                invalid.0.to_owned(),
                newest.0.to_owned(),
                middle.0.to_owned(),
                oldest.0.to_owned(),
            ],
            "candidates must be queried newest-mtime first with .drv excluded"
        );
        assert_eq!(
            fixture.admitted_hashes_in_order(),
            vec![
                newest.0[..32].to_owned(),
                middle.0[..32].to_owned(),
                oldest.0[..32].to_owned(),
            ],
            "valid pre-existing paths must be admitted newest-mtime first, skipping invalid paths"
        );

        let holdings = fixture
            .metadata
            .holdings()
            .expect("holdings ready after first scan");
        for (name, bytes) in [newest, middle, oldest] {
            let hash = &name[..32];
            let nar_key = NarHashKey::from_raw_nar(bytes);
            assert!(
                holdings
                    .store
                    .contains(&fabric_libp2p::holdings::store_fingerprint(hash)),
                "store set lists {name}"
            );
            assert!(
                holdings
                    .nar
                    .contains(&fabric_libp2p::holdings::nar_fingerprint(
                        nar_key.as_bytes()
                    )),
                "nar set lists pre-existing {name} without any LAN request"
            );
            assert!(
                holdings
                    .custom
                    .contains(&fabric_libp2p::holdings::store_fingerprint(hash)),
                "custom set lists unsigned pre-existing {name}"
            );
        }
    }

    /// Startup admission stops once `path_limit` is reached (never churning past the
    /// configured budget) and aborts cleanly when the index server handle is dropped.
    #[tokio::test]
    async fn startup_admission_stops_at_path_limit_and_aborts_cleanly_on_drop() {
        let p1 = (
            "00000000000000000000000000000000-p1",
            b"payload-one".as_slice(),
        );
        let p2 = (
            "11111111111111111111111111111111-p2",
            b"payload-two".as_slice(),
        );
        let p3 = (
            "22222222222222222222222222222222-p3",
            b"payload-three".as_slice(),
        );
        let p4 = (
            "33333333333333333333333333333333-p4",
            b"payload-four".as_slice(),
        );

        // Part A: stops at path_limit = 2, admitting only the 2 newest paths.
        let fast = StartupAdmissionPace {
            initial_delay: Duration::ZERO,
            min_pace: Duration::from_millis(5),
            duty_spacing: 0,
        };
        let limited = StartupAdmissionFixture::start(
            95,
            "startup-admit-limit",
            2,
            fast,
            &[
                (p1.0, p1.1, Duration::from_secs(400), true),
                (p2.0, p2.1, Duration::from_secs(300), true),
                (p3.0, p3.1, Duration::from_secs(20), true),
                (p4.0, p4.1, Duration::from_secs(5), true),
            ],
        )
        .await;
        let _task_a = limited.metadata.start_store_index();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while limited.metadata.servable_len() < 2 {
            assert!(std::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(limited.metadata.servable_len(), 2);
        assert_eq!(
            limited.admitted_hashes_in_order(),
            vec![p4.0[..32].to_owned(), p3.0[..32].to_owned()],
            "startup backfill stops at path_limit with the 2 newest paths"
        );

        // Part B: dropping the server handle aborts startup backfill cleanly.
        let slow = StartupAdmissionPace {
            initial_delay: Duration::ZERO,
            min_pace: Duration::from_millis(300),
            duty_spacing: 0,
        };
        let abortable = StartupAdmissionFixture::start(
            99,
            "startup-admit-abort",
            16,
            slow,
            &[
                (p1.0, p1.1, Duration::from_secs(400), true),
                (p2.0, p2.1, Duration::from_secs(300), true),
                (p3.0, p3.1, Duration::from_secs(20), true),
                (p4.0, p4.1, Duration::from_secs(5), true),
            ],
        )
        .await;
        let task_b = abortable.metadata.start_store_index();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while abortable.metadata.servable_len() < 1 {
            assert!(std::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        drop(task_b);
        let at_drop = abortable.metadata.servable_len();
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert_eq!(
            abortable.metadata.servable_len(),
            at_drop,
            "dropping start_store_index handle must stop background startup admission"
        );
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn proof_only_origin_404_allows_lan_metadata() {
        let status: u16 = kani::any();
        let delegated: bool = kani::any();
        let action = authority_action(status, delegated);
        assert_eq!(
            action == AuthorityAction::AskLan,
            status == 404 && !delegated
        );
        assert_eq!(
            action == AuthorityAction::Verify,
            status == 200 && !delegated
        );
    }

    #[kani::proof]
    fn proof_metadata_limit_preserves_shorter_caller_deadline() {
        let ms: u64 = kani::any();
        let grant = Duration::from_millis(ms);
        let limit = metadata_limit(Some(grant));
        assert!(limit <= LAN_METADATA_TIMEOUT && limit <= grant);
        assert_eq!(limit.is_zero(), grant.is_zero());
        assert_eq!(metadata_limit(None), LAN_METADATA_TIMEOUT);
    }
}
