---
id: TASK-360
title: >-
  Choose the rustls crypto provider for the upstream client (ring is deprecated
  from rustls 0.23.48)
status: Done
assignee: []
created_date: '2026-12-05T15:56:00Z'
updated_date: '2026-12-17T08:54:00Z'
labels:
  - security
  - deps
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
rustls 0.23.48 deprecates rustls::crypto::ring::default_provider ('no support for post-quantum algorithms'). daemon-core/src/upstream.rs builds its upstream TLS config from it, so any rustls >= 0.23.48 fails just lint (-D warnings). Cargo.lock is held at rustls 0.23.47, which fixes RUSTSEC-2026-0285/-0346/-0348/-0349 (fixed from 0.23.46). libp2p-quic 0.14 already links aws-lc-rs (X25519MLKEM768 for QUIC), so moving the upstream client to the aws-lc-rs provider adds no new C dependency. Decide and switch, then let rustls float to the latest 0.23.x.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 daemon-core's upstream client uses a non-deprecated rustls provider (or the choice to stay on ring is recorded with a reason)
- [ ] #2 Cargo.lock carries the latest rustls 0.23.x; just lint and just audit pass
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at c51cfc1 (merge of ac23bab). Switched daemon-core/src/upstream.rs (production client_config_with_roots and test configs) and daemon-core/Cargo.toml from deprecated ring to rustls::crypto::aws_lc_rs::default_provider() (aws-lc-rs already in closure via libp2p-quic) and updated rustls 0.23.47 -> 0.23.49 in Cargo.lock and fuzz/Cargo.lock. just clippy (-D warnings), just fuzz-check, just kani (22/22), and PROPTEST_CASES=256 just cargo-test (94 suites, 1414 passed) all green with zero rustls advisories.
<!-- SECTION:FINAL_SUMMARY:END -->
