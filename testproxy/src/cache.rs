//! On-disk cache with atomic writes.
//!
//! Layout mirrors the upstream cache exactly (`nix-cache-info`,
//! `<hash>.narinfo`, `nar/<file>.nar[.xz|.zst]`), so the cached tree is itself a
//! servable static binary cache. Every write lands in `<root>/.tmp/` and is
//! `rename(2)`d into place, which is atomic on a single filesystem: a concurrent
//! reader sees either no file (a miss) or a wholly-complete one, never a partial
//! or torn write. This is the AC#3 integrity guarantee, and it is why fault
//! injection never touches these bytes - faults corrupt only the client-facing
//! egress stream (see `proxy.rs`), so the cache always holds upstream-correct
//! data even while a corrupt/truncate fault is active.

use rustix::fs::{AtFlags, Dir, Mode, OFlags, mkdirat, openat, renameat, unlinkat};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Shared limit for metadata received from upstream or read from disk.
pub(crate) const METADATA_BODY_LIMIT: usize = 1024 * 1024;

/// A content-addressed-by-path disk cache rooted at a directory.
#[derive(Clone)]
pub struct DiskCache {
    root: PathBuf,
    directory: Arc<File>,
    staging: Arc<File>,
}

// Walk a single component relative to a pinned directory. The caller owns
// the cache tree and its parents. No other process may move directories,
// mount filesystems or plant hard links inside it while the proxy is live.
fn child(parent: &File, name: &OsStr, create: bool) -> io::Result<File> {
    if create {
        match mkdirat(parent, name, Mode::RWXU) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?
    .into())
}

impl DiskCache {
    /// Create (if needed) the cache root and its sibling `.tmp` directory.
    /// The tmp dir lives *under* the root so `rename` stays within one
    /// filesystem and therefore stays atomic.
    ///
    /// Reaps any orphaned `.tmp/*` files a previous crash left BETWEEN write and
    /// rename (task-13 codex finding): a completed write is always renamed out of
    /// `.tmp`, so anything still there is a dead partial and never a servable
    /// entry - removing it on startup stops the staging area leaking across
    /// restarts (the narinfo cache already does this; the testproxy cache now
    /// matches).
    pub fn new(root: PathBuf) -> io::Result<Self> {
        let mut directory = File::open(if root.is_absolute() { "/" } else { "." })?;
        for component in root.components() {
            match component {
                Component::Normal(name) => directory = child(&directory, name, true)?,
                Component::ParentDir => directory = child(&directory, OsStr::new(".."), false)?,
                _ => {}
            }
        }
        let staging = child(&directory, OsStr::new(".tmp"), true)?;
        for entry in Dir::read_from(&staging)? {
            let entry = entry?;
            let name = entry.file_name();
            if !matches!(name.to_bytes(), b"." | b"..") {
                // unlinkat removes the entry itself, including dangling links.
                let _ = unlinkat(&staging, name, AtFlags::empty());
            }
        }
        Ok(DiskCache {
            root,
            directory: Arc::new(directory),
            staging: Arc::new(staging),
        })
    }

    fn destination<'a>(&self, path: &'a Path, create: bool) -> io::Result<(File, &'a OsStr)> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid cache path");
        let mut parts = path
            .strip_prefix(&self.root)
            .map_err(|_| invalid())?
            .components();
        let Some(Component::Normal(name)) = parts.next_back() else {
            return Err(invalid());
        };
        let mut dir = self.directory.try_clone()?;
        for part in parts {
            let Component::Normal(component) = part else {
                return Err(invalid());
            };
            if component == ".tmp" {
                return Err(invalid());
            }
            dir = child(&dir, component, create)?;
        }
        Ok((dir, name))
    }

    /// Map a request path to its on-disk location, rejecting anything that
    /// could escape the cache root or name a hostile file. A fixture still gets a
    /// sanitised path: `..`, empty, current-dir, and any component carrying a NUL
    /// or ASCII control byte are refused (fail fast) rather than silently
    /// normalised. Containment is the load-bearing guarantee; the control-byte
    /// reject is hygiene (a NUL in a cache filename is always hostile/invalid).
    pub fn resolve(&self, request_path: &str) -> Option<PathBuf> {
        let relative = request_path.strip_prefix('/').unwrap_or(request_path);
        if relative.is_empty() {
            return None;
        }
        for component in relative.split('/') {
            if component.is_empty() || component == "." || component == ".." || component == ".tmp"
            {
                return None;
            }
            if component.bytes().any(|b| b < 0x20 || b == 0x7f) {
                return None;
            }
        }
        Some(self.root.join(relative))
    }

    /// Open a cached file for reading if it exists, returning its length too
    /// (needed to advertise `Content-Length` when serving a hit).
    pub fn open(&self, disk_path: &Path) -> Option<(File, u64)> {
        let (dir, name) = self.destination(disk_path, false).ok()?;
        let file = File::from(
            openat(
                &dir,
                name,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .ok()?,
        );
        let meta = file.metadata().ok()?;
        meta.is_file().then_some((file, meta.len()))
    }

    /// Read a small cached entry (metadata: cache-info / narinfo) wholly into
    /// memory. NARs must never use this - they stream through [`CacheWriter`].
    pub fn read_small(&self, disk_path: &Path) -> Option<Vec<u8>> {
        let (file, len) = self.open(disk_path)?;
        if len > METADATA_BODY_LIMIT as u64 {
            return None;
        }
        let mut bytes = Vec::with_capacity(len as usize);
        file.take(METADATA_BODY_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        (bytes.len() as u64 == len).then_some(bytes)
    }

    /// Begin an atomic write: a fresh uniquely-named tmp file. Commit renames
    /// it into place; dropping without committing removes it.
    pub fn begin_write(&self) -> io::Result<CacheWriter> {
        let unique = format!(
            "{}-{}-{}",
            process::id(),
            TMP_COUNTER.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        let file = File::from(openat(
            &*self.staging,
            unique.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        Ok(CacheWriter {
            file: Some(file),
            cache: self.clone(),
            temporary: unique,
            committed: false,
        })
    }

    /// Store a small in-memory entry atomically (metadata path).
    pub fn store_small(&self, disk_path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut writer = self.begin_write()?;
        writer.write_all(bytes)?;
        writer.commit(disk_path)
    }
}

/// An in-progress atomic cache write. Bytes go to a tmp file; [`commit`] renames
/// it over the final path. If dropped uncommitted (e.g. a fetch failed partway),
/// the tmp file is cleaned up so a failed fetch never leaves cache residue.
///
/// [`commit`]: CacheWriter::commit
pub struct CacheWriter {
    file: Option<File>,
    cache: DiskCache,
    temporary: String,
    committed: bool,
}

impl CacheWriter {
    /// Atomically publish the written bytes at `final_path`, creating parent
    /// directories as needed. After this the entry is a complete cache hit for
    /// any subsequent request.
    pub fn commit(mut self, final_path: &Path) -> io::Result<()> {
        // Flush + fsync so the rename cannot outrun the data on a crash.
        if let Some(file) = self.file.take() {
            file.sync_all()?;
        }
        let (dir, name) = self.cache.destination(final_path, true)?;
        renameat(&*self.cache.staging, self.temporary.as_str(), &dir, name)?;
        self.committed = true;
        Ok(())
    }
}

impl Write for CacheWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.as_mut().expect("write after commit").write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.as_mut().expect("flush after commit").flush()
    }
}

impl Drop for CacheWriter {
    fn drop(&mut self) {
        if !self.committed {
            // Best-effort cleanup: a leftover tmp file is harmless (it is never
            // served - only committed final paths are), but leaving it would be
            // untidy and could accumulate under a fault-heavy soak.
            let _ = unlinkat(
                &*self.cache.staging,
                self.temporary.as_str(),
                AtFlags::empty(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{DirBuilderExt, symlink};

    struct PrivateTree(PathBuf);

    impl PrivateTree {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "testproxy-sec53-{}-{}-{}",
                process::id(),
                TMP_COUNTER.fetch_add(1, Ordering::Relaxed),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for PrivateTree {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn security_read_small_rejects_cached_metadata_above_one_mib() {
        const LIMIT: u64 = 1024 * 1024;
        let tree = PrivateTree::new();
        let cache = DiskCache::new(tree.0.join("cache")).unwrap();
        for path in ["/example.narinfo", "/nix-cache-info"] {
            let disk = cache.resolve(path).unwrap();
            // Seed a sparse file directly, bypassing upstream ingestion.
            let file = File::create(&disk).unwrap();
            file.set_len(LIMIT).unwrap();
            assert_eq!(cache.read_small(&disk).unwrap().len() as u64, LIMIT);
            file.set_len(LIMIT + 1).unwrap();
            assert!(
                cache.read_small(&disk).is_none(),
                "oversized {path} must be a cache miss"
            );
        }
    }

    #[test]
    fn security_sec53_staging_symlink_cannot_redirect_orphan_cleanup() {
        let tree = PrivateTree::new();
        let root = tree.0.join("cache");
        let victim = tree.0.join("victim");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&victim).unwrap();
        fs::write(victim.join("sentinel"), b"keep").unwrap();
        symlink(&victim, root.join(".tmp")).unwrap();
        let refused = DiskCache::new(root).is_err();
        assert_eq!(
            fs::read(victim.join("sentinel")).ok().as_deref(),
            Some(&b"keep"[..])
        );
        assert!(refused);
    }

    #[test]
    fn security_sec53_root_symlink_cannot_redirect_orphan_cleanup() {
        let tree = PrivateTree::new();
        let victim = tree.0.join("victim");
        fs::create_dir_all(victim.join(".tmp")).unwrap();
        let sentinel = victim.join(".tmp/sentinel");
        fs::write(&sentinel, b"keep").unwrap();
        let root = tree.0.join("cache");
        symlink(&victim, &root).unwrap();
        let refused = DiskCache::new(root).is_err();
        assert_eq!(fs::read(sentinel).ok().as_deref(), Some(&b"keep"[..]));
        assert!(refused);
    }

    #[test]
    fn security_sec53_cache_hits_and_commits_cannot_follow_links() {
        let tree = PrivateTree::new();
        let root = tree.0.join("cache");
        let victim = tree.0.join("victim");
        fs::create_dir(&victim).unwrap();
        let sentinel = victim.join("private.nar");
        fs::write(&sentinel, b"keep").unwrap();
        let cache = DiskCache::new(root.clone()).unwrap();
        let nested = cache.resolve("/nar/private.nar").unwrap();
        let direct = cache.resolve("/private.narinfo").unwrap();
        // A path may have been resolved before a link appeared.
        symlink(&victim, root.join("nar")).unwrap();
        symlink(&sentinel, &direct).unwrap();
        let nar_hit = cache.open(&nested).is_some();
        let metadata_hit = cache.read_small(&direct).is_some();
        let published = cache.store_small(&nested, b"overwrite").is_ok();
        assert_eq!(fs::read(sentinel).unwrap(), b"keep");
        assert!(!nar_hit && !metadata_hit && !published);
    }

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "testproxy-cache-{}-{}",
            process::id(),
            TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolve_rejects_traversal() {
        let cache = DiskCache::new(scratch()).unwrap();
        assert!(cache.resolve("/nar/abc.nar").is_some());
        assert!(cache.resolve("/../etc/passwd").is_none());
        assert!(cache.resolve("/nar/../../x").is_none());
        assert!(cache.resolve("/").is_none());
    }

    // ---- AC#3 fuzz: no request path may resolve outside the cache root ------

    /// Seeded xorshift64* PRNG - reproducible, no dependency, no entropy flake.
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

    #[test]
    fn resolve_rejects_control_bytes_and_reaps_tmp() {
        let root = scratch();
        {
            let cache = DiskCache::new(root.clone()).unwrap();
            // Control/NUL bytes in a component are rejected (contained anyway, but
            // hostile/invalid as a filename).
            assert!(cache.resolve("/nar/a\0b.nar").is_none(), "NUL rejected");
            assert!(
                cache.resolve("/nar/a\x01b").is_none(),
                "control byte rejected"
            );
            assert!(cache.resolve("/nar/ok.nar").is_some());
            // Plant an orphan .tmp file (a crash-between-write-and-rename residue).
            fs::write(cache.root.join(".tmp").join("orphan-123"), b"partial").unwrap();
            assert!(cache.root.join(".tmp").join("orphan-123").exists());
        }
        // A fresh cache over the SAME root sweeps the staging area on startup.
        let cache2 = DiskCache::new(root.clone()).unwrap();
        assert!(
            !cache2.root.join(".tmp").join("orphan-123").exists(),
            "startup must reap orphaned .tmp partials (no leak across restart)"
        );
    }

    #[test]
    fn fuzz_request_paths_never_escape_cache_root() {
        let root = scratch();
        let cache = DiskCache::new(root.clone()).unwrap();
        const POISON: &[&str] = &[
            "..",
            "../",
            "..%2f",
            "/",
            "//",
            "etc",
            "passwd",
            "nar",
            "abc.nar",
            ".",
            "a",
            "\0",
            "%2e%2e",
            "..\\",
            "0abc",
            "x",
            "café",
            "ﬁ",
            "\x7f",
            "\x01",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ];
        let mut rng = Rng(0x0bad_c0de_dead_1234);
        let mut accepted = 0usize;
        for _ in 0..20_000 {
            // Build a random '/'-joined path from poison + legit fragments.
            let mut path = String::from("/");
            let parts = 1 + rng.below(6);
            for i in 0..parts {
                if i > 0 {
                    path.push('/');
                }
                path.push_str(POISON[rng.below(POISON.len())]);
            }
            match cache.resolve(&path) {
                None => {} // rejected before any filesystem access
                Some(disk) => {
                    accepted += 1;
                    // Containment: every accepted path stays strictly under root,
                    // and no component is a traversal or empty segment.
                    assert!(
                        disk.starts_with(&root),
                        "accepted path {path:?} escaped root: {disk:?}"
                    );
                    let extra: Vec<_> = disk
                        .strip_prefix(&root)
                        .unwrap()
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .collect();
                    assert!(
                        extra.iter().all(|c| c != ".." && c != "." && !c.is_empty()),
                        "accepted path {path:?} has a traversal component: {extra:?}"
                    );
                }
            }
        }
        // Non-vacuous: a plainly-valid path IS accepted and lands under root.
        let ok = cache.resolve("/nar/abcd.nar.xz").unwrap();
        assert!(ok.starts_with(&root));
        assert!(
            accepted < 20_000,
            "fuzz must reject SOME hostile paths (else vacuous), accepted {accepted}"
        );
    }

    #[test]
    fn commit_is_all_or_nothing() {
        let cache = DiskCache::new(scratch()).unwrap();
        let target = cache.resolve("/nar/x.nar").unwrap();

        // Dropped-without-commit leaves no final file and no tmp residue.
        {
            let mut w = cache.begin_write().unwrap();
            w.write_all(b"partial").unwrap();
        }
        assert!(!target.exists());
        assert_eq!(fs::read_dir(cache.root.join(".tmp")).unwrap().count(), 0);

        // Commit publishes the whole content atomically.
        let mut w = cache.begin_write().unwrap();
        w.write_all(b"complete").unwrap();
        w.commit(&target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"complete");
    }
}
