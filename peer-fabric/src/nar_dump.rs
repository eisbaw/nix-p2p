//! In-process NAR serialisation for small store paths (the lan-share overhead goal).
//!
//! Serving a store path to a LAN peer would otherwise spawn `nix-store --dump` twice per
//! serve (Bao outboard pass, then the streaming pass). For a small path the two process
//! startups cost more than a WAN round trip to cache.nixos.org, so a LAN peer was slower
//! than the CDN. Paths up to [`IN_PROCESS_MAX_BYTES`] are serialised here, in memory, once.
//! This is implementation code shared BELOW the peer-fabric seam (the `codec` precedent) so
//! that BOTH consumers run one serialiser: the daemon's verify pass
//! (`daemon-core::CommandNarDumper`) and a backend's serve-time production
//! (`fabric-libp2p`'s in-process store-path source, which calls [`dump`] on a
//! `spawn_blocking` worker only after the serve was admitted).
//!
//! The format is Nix's NAR ("nix-archive-1"): every token is a u64 little-endian length, the
//! bytes, then zero padding to 8 bytes; directory entries are sorted by name bytes; a regular
//! file is executable when its owner-execute bit is set. A serialisation bug cannot corrupt
//! anything: the consumer verifies the BLAKE3 content key and Nix verifies the signed NarHash,
//! so a wrong byte is a rejected transfer and an upstream fallback. The test below compares
//! the output with `nix-store --dump` byte for byte.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Largest NAR serialised in process; bigger paths keep the `nix-store --dump` process path.
pub const IN_PROCESS_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Serialise `path` as a NAR, failing once the output would exceed `limit` bytes.
pub fn dump(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    token(&mut out, b"nix-archive-1", limit)?;
    node(&mut out, path, limit)?;
    Ok(out)
}

fn token(out: &mut Vec<u8>, bytes: &[u8], limit: u64) -> std::io::Result<()> {
    let padded = bytes.len().div_ceil(8) * 8;
    if (out.len() + 8 + padded) as u64 > limit {
        return Err(std::io::Error::other("NAR exceeds the in-process limit"));
    }
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
    out.resize(out.len() + padded - bytes.len(), 0);
    Ok(())
}

fn node(out: &mut Vec<u8>, path: &Path, limit: u64) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let meta = std::fs::symlink_metadata(path)?;
    token(out, b"(", limit)?;
    token(out, b"type", limit)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        token(out, b"symlink", limit)?;
        token(out, b"target", limit)?;
        token(out, std::fs::read_link(path)?.as_os_str().as_bytes(), limit)?;
    } else if kind.is_file() {
        token(out, b"regular", limit)?;
        if meta.permissions().mode() & 0o100 != 0 {
            token(out, b"executable", limit)?;
            token(out, b"", limit)?;
        }
        token(out, b"contents", limit)?;
        if meta.len() > limit {
            return Err(std::io::Error::other("NAR exceeds the in-process limit"));
        }
        token(out, &std::fs::read(path)?, limit)?;
    } else if kind.is_dir() {
        token(out, b"directory", limit)?;
        let mut names: Vec<_> = std::fs::read_dir(path)?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<Result<_, _>>()?;
        names.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        for name in names {
            token(out, b"entry", limit)?;
            token(out, b"(", limit)?;
            token(out, b"name", limit)?;
            token(out, name.as_bytes(), limit)?;
            token(out, b"node", limit)?;
            node(out, &path.join(&name), limit)?;
            token(out, b")", limit)?;
        }
    } else {
        return Err(std::io::Error::other(
            "unsupported file type in a store path",
        ));
    }
    token(out, b")", limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Byte-identical to `nix-store --dump` on a tree with a nested directory, an
    /// executable, a symlink, an empty file and names that sort differently by bytes.
    #[test]
    fn matches_nix_store_dump() {
        let root = std::env::temp_dir().join(format!("nix-p2p-nardump-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub/deeper")).unwrap();
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::write(root.join("B"), b"").unwrap();
        std::fs::write(root.join("sub/deeper/x"), vec![7u8; 9000]).unwrap();
        let exe = root.join("run");
        std::fs::write(&exe, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("a.txt", root.join("link")).unwrap();

        let mine = dump(&root, IN_PROCESS_MAX_BYTES).unwrap();
        let theirs = match std::process::Command::new("nix-store")
            .arg("--dump")
            .arg(&root)
            .output()
        {
            Ok(o) if o.status.success() => o.stdout,
            other => {
                eprintln!("nix-store unavailable, skipping the byte comparison: {other:?}");
                let _ = std::fs::remove_dir_all(&root);
                return;
            }
        };
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(mine.len(), theirs.len());
        assert!(
            mine == theirs,
            "in-process NAR differs from nix-store --dump"
        );
    }

    #[test]
    fn refuses_past_the_limit() {
        let f = std::env::temp_dir().join(format!("nix-p2p-nardump-big-{}", std::process::id()));
        std::fs::write(&f, vec![0u8; 4096]).unwrap();
        assert!(dump(&f, 1024).is_err());
        assert!(dump(&f, 8192).is_ok());
        let _ = std::fs::remove_file(&f);
    }
}
