//! Coverage-guided fuzz target for narinfo rewrite, correlation parsing, and
//! on-disk narinfo cache entry decoding.
//!
//! Invariants: never panics; deterministic; whenever `to_raw` returns `Ok`,
//! every signed field (`StorePath`, `NarHash`, `NarSize`, `References`, `Sig`,
//! `Deriver`, `CA`) in the output is byte-identical to the input; any accepted
//! cache entry re-encodes and re-decodes identically.
#![no_main]

use daemon_core::catalog::parse_correlation;
use daemon_core::fuzz_support::decode_and_roundtrip_narinfo_cache_entry;
use daemon_core::narinfo_cache::is_well_formed_narinfo;
use daemon_core::rewrite::{absolute_url, apply, to_raw, REWRITE_ALLOWLIST, SIGNED_FIELDS};
use libfuzzer_sys::fuzz_target;

fn is_field_line(line: &[u8], key: &[u8]) -> bool {
    line.len() > key.len() && line.starts_with(key) && line[key.len()] == b':'
}

fn signed_field_lines<'a>(body: &'a [u8], key: &[u8]) -> Vec<&'a [u8]> {
    body.split(|&b| b == b'\n')
        .filter(|line| is_field_line(line, key))
        .collect()
}

fuzz_target!(|body: &[u8]| {
    let first = to_raw(body);
    assert_eq!(first, to_raw(body), "to_raw is non-deterministic");

    let _ = apply(body);
    let _ = absolute_url(body, "https://cache.nixos.org");
    let _ = is_well_formed_narinfo(body);

    let corr = parse_correlation(body);
    assert_eq!(
        corr,
        parse_correlation(body),
        "parse_correlation is non-deterministic"
    );

    if let Some(roundtrip_ok) = decode_and_roundtrip_narinfo_cache_entry(body) {
        assert!(
            roundtrip_ok,
            "accepted narinfo cache entry failed encode/decode roundtrip"
        );
    }

    if let Ok(rewritten) = first {
        // Two 120-byte digests plus the fixed transport fields.
        assert!(rewritten.body.len() <= body.len().saturating_add(368));
        assert!(rewritten.body.len() <= daemon_core::source::MAX_NARINFO_BYTES);
        assert!(rewritten.nar_hash.is_ascii() && rewritten.nar_hash.len() <= 120);
        for field in REWRITE_ALLOWLIST {
            assert!(signed_field_lines(body, field.as_bytes()).len() <= 1);
        }
        assert!(
            !rewritten.nar_hash.is_empty(),
            "to_raw Ok with empty NarHash"
        );
        assert!(
            !rewritten.url_token.is_empty(),
            "to_raw Ok with empty url_token"
        );

        // Every signed field line (StorePath, NarHash, NarSize, References, Sig,
        // Deriver, CA) must survive verbatim and in the exact same order.
        for field in SIGNED_FIELDS {
            assert_eq!(
                signed_field_lines(&rewritten.body, field.as_bytes()),
                signed_field_lines(body, field.as_bytes()),
                "to_raw mutated signed field {field}"
            );
        }

        // Line-by-line structural check: only lines whose field name is in
        // REWRITE_ALLOWLIST may differ from the input.
        let in_lines: Vec<&[u8]> = body.split(|&b| b == b'\n').collect();
        let out_lines: Vec<&[u8]> = rewritten.body.split(|&b| b == b'\n').collect();
        assert_eq!(in_lines.len(), out_lines.len(), "to_raw changed line count");
        for (in_line, out_line) in in_lines.iter().zip(out_lines.iter()) {
            let allowlisted = REWRITE_ALLOWLIST
                .iter()
                .any(|f| is_field_line(in_line, f.as_bytes()));
            if !allowlisted {
                assert_eq!(out_line, in_line, "to_raw modified a non-allowlisted line");
            }
        }
    }
});
