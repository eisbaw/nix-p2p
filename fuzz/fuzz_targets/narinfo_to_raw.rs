//! Coverage-guided twin of daemon-core `fuzz::fuzz_narinfo_to_raw`: the untrusted
//! narinfo bytes -> raw-NAR rewrite. Same invariants: no panic, deterministic, and
//! on `Ok` the signed NarHash survives verbatim with non-empty identity fields.
#![no_main]

use daemon_core::narinfo_cache::is_well_formed_narinfo;
use daemon_core::rewrite::{apply, to_raw};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|body: &[u8]| {
    let first = to_raw(body);
    let _ = apply(body);
    let _ = is_well_formed_narinfo(body);
    assert_eq!(first, to_raw(body), "to_raw is non-deterministic");
    if let Ok(r) = first {
        assert!(r.body.len() <= body.len().saturating_add(368));
        assert!(r.body.len() <= daemon_core::source::MAX_NARINFO_BYTES);
        assert!(!r.nar_hash.is_empty(), "Ok with an empty NarHash");
        assert!(!r.url_token.is_empty(), "Ok with an empty url_token");
        assert!(
            r.body
                .windows(r.nar_hash.len())
                .any(|w| w == r.nar_hash.as_bytes()),
            "the rewritten body dropped the signed NarHash"
        );
    }
});
