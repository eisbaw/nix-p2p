---
id: TASK-408
title: >-
  Fuzzing workspace (cargo-fuzz + just fuzz-check) for HTTP framing, narinfo,
  LAN wire codecs, and LAN provenance
status: To Do
assignee: []
created_date: '2026-12-16T22:42:00Z'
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
