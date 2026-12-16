---
id: TASK-408
title: >-
  Fuzzing workspace (cargo-fuzz + just fuzz-check) for HTTP framing, narinfo,
  LAN wire codecs, and LAN provenance
status: Done
assignee: []
created_date: '2026-12-16T22:42:00Z'
updated_date: '2026-12-16T23:16:00Z'
labels:
  - hardening
  - testing
  - fuzzing
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Adopt scorpion-grade fuzzing rigor on nix-p2p's untrusted wire/HTTP/disk parser boundaries: add a dedicated fuzz/ workspace with tracked fuzz/Cargo.lock and a FAST-tier 'just fuzz-check' (cd fuzz && cargo check --locked --bins) wired into CI so crate changes cannot silently break fuzz targets, plus 'just fuzz-ci' for BROAD/nightly runs. Targets: (1) HTTP header/framing hygiene (connection_header_is_malformed, has_unsupported_transfer_coding, has_ambiguous_framing); (2) narinfo parser/rewriter & cache decode (rewrite::to_raw, parse_correlation, Entry::decode); (3) LAN wire codecs (holdings v2/v3 Exact/Bloom decode, lan_metadata frame decode, /nar/4 header + Bao framing, ProviderRecord decode/verify); (4) LAN IP/multiaddr provenance classifier (multiaddr_lan_provenance, ip_is_provably_private).
<!-- SECTION:DESCRIPTION:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at bd33d89 (merge of 6bf4279). Four new real libfuzzer-sys targets added to the standalone fuzz/ workspace (with opt-in fuzzing feature helpers keeping default production APIs untouched): (1) fuzz_http_framing (Connection whitespace/tchar fail-closed, TE empty/multi-member fail-closed, ambiguous framing, hop-by-hop stripping); (2) fuzz_narinfo_rewrite (to_raw/apply/absolute_url/parse_correlation/Entry::decode roundtrip + signed-field byte-identity invariant); (3) fuzz_lan_wire_codecs (holdings v2/v3 Exact/Bloom, ProviderRecord, /nar/4 header framing); (4) fuzz_lan_provenance (multiaddr_lan_provenance/ip_is_provably_private/ip_is_lan_literal invariants). Added FAST-tier 'just fuzz-check' (cd fuzz && cargo check --locked --bins), wired into both GitHub and GitLab CI, and smoked all 4 targets with real libFuzzer + ASan on nix develop .#fuzz. Full gates green (92 suites, 1355 passed, 0 failed).
<!-- SECTION:FINAL_SUMMARY:END -->
