//! AC#5 (the compile-time seam): all Nix cache-upstream HTTP access goes through
//! the traits, so cache-client calls are confined to `upstream.rs`. This test greps
//! the daemon serving source to keep that boundary honest - a new cache client in the
//! serving layer (or any other module) still fails here.
//!
//! ## Scope
//!
//! The scan covers this crate's `src` (the serving core, including `upstream.rs`, the ONLY
//! sanctioned cache-HTTP client). The `daemon-libp2p` binary crate is outside it: its
//! `admin_get` loopback client talks to the daemon's own admin endpoint, not a cache.
//!
//! It reads `src/` relative to `CARGO_MANIFEST_DIR` (present in every build,
//! including the Nix sandbox where the workspace source is the cleaned cargo source) and
//! references no fixture tree or dev-shell env, so the source guard is satisfied.

use std::fs;
use std::path::{Path, PathBuf};

/// Markers that identify an HTTP client implementation. They are permitted only in
/// the cache-upstream owner.
const CLIENT_MARKERS: &[&str] = &[
    "client::conn",
    "TcpStream::connect",
    "handshake(",
    "send_request",
];

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read src dir") {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn cache_http_client_calls_are_confined_to_upstream() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rs_files(&manifest.join("src"), &mut files);
    assert!(!files.is_empty(), "found no source files to scan");

    let mut upstream_had_markers = false;
    for file in &files {
        let name = file.file_name().unwrap().to_string_lossy().to_string();
        let text = fs::read_to_string(file).unwrap();
        let hits: Vec<&str> = CLIENT_MARKERS
            .iter()
            .copied()
            .filter(|m| text.contains(m))
            .collect();
        match name.as_str() {
            "upstream.rs" => upstream_had_markers = !hits.is_empty(),
            _ => {
                assert!(
                    hits.is_empty(),
                    "{name} contains HTTP-client marker(s) {hits:?} - Nix cache-upstream access must go through upstream.rs"
                );
            }
        }
    }

    // The test is only meaningful if the markers are real: upstream.rs must
    // actually contain them, or we would be asserting the absence of nothing.
    assert!(
        upstream_had_markers,
        "upstream.rs contains none of {CLIENT_MARKERS:?} - the markers are stale, \
         so the scan proves nothing"
    );
}
