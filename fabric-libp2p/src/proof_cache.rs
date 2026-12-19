//! Disposable pre-order Bao proof pairs. The daemon owns the locked state directory.
//! 256 direct-mapped slots, each at most 1 MiB plus a size header. No NAR payloads.
//! A collision, interrupted write or incompatible proof costs another dump.
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::nar_v4::{BAO_BLOCK_SIZE, valid_cached_pairs};
use bao_tree::io::outboard::PreOrderOutboard;
use bao_tree::{BaoTree, blake3::Hash};

pub(crate) type LockedDir = (PathBuf, std::sync::Arc<crate::persist::StateDirLock>);

const MAX_PROOF: u64 = 1024 * 1024;

pub(crate) fn slot(dir: &Path, root: Hash) -> PathBuf {
    dir.join(format!("bao-v1-{:02x}.pairs", root.as_bytes()[0]))
}

pub(crate) fn load(path: &Path, root: Hash, size: u64) -> Option<PreOrderOutboard<Vec<u8>>> {
    let tree = BaoTree::new(size, BAO_BLOCK_SIZE);
    let len = tree.outboard_size();
    if !(1..=MAX_PROOF).contains(&len) {
        return None;
    }
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() != len + 8 {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path).ok()?;
    let mut header = [0; 8];
    file.read_exact(&mut header).ok()?;
    if header != size.to_le_bytes() {
        return None;
    }
    let mut data = vec![0; len as usize];
    file.read_exact(&mut data).ok()?;
    if file.read(&mut [0]).ok()? != 0 {
        return None;
    }
    let proof = PreOrderOutboard { root, tree, data };
    valid_cached_pairs(&proof).then_some(proof)
}

pub(crate) fn store(path: &Path, proof: &PreOrderOutboard<Vec<u8>>) -> std::io::Result<()> {
    if proof.data.is_empty() || proof.data.len() > MAX_PROOF as usize {
        return Ok(());
    }
    // One fixed temporary file per slot also bounds leftovers after a crash.
    // The state directory lock excludes other daemons. Serialize publishers only.
    static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file: File = options.open(&tmp)?;
    let result = (|| {
        file.write_all(&proof.tree.size().to_le_bytes())?;
        file.write_all(&proof.data)?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

#[cfg(kani)]
mod cache_proofs {
    use super::*;

    /// This proves the geometry used to size cache reads. Filesystem
    /// behavior and the contents of the proof are outside its scope.
    #[kani::proof]
    fn proof_cache_geometry_and_header_fit_all_sizes() {
        let size: u64 = kani::any();
        let len = BaoTree::new(size, BAO_BLOCK_SIZE).outboard_size();
        let pairs = size.saturating_sub(1) >> 16;
        assert_eq!(len, pairs * 64);
        let fits = (1..=MAX_PROOF).contains(&len);
        assert_eq!(fits, size > 65536 && size <= 1_073_807_360);
        if fits {
            assert_eq!(len as usize as u64, len);
            assert!(len + 8 <= 1_048_584);
        }
    }
}
