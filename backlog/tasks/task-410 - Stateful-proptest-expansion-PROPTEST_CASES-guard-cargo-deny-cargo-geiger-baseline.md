---
id: TASK-410
title: >-
  Stateful proptest expansion + PROPTEST_CASES guard + cargo-deny/cargo-geiger
  baseline
status: Done
assignee: []
created_date: '2026-12-16T22:42:00Z'
updated_date: '2026-12-16T23:44:00Z'
labels:
  - hardening
  - testing
  - proptest
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Adopt scorpion-style property-testing and supply-chain/unsafe hygiene: (1) add a FAST guard verifying no proptest ignores PROPTEST_CASES and no crate hides feature-gated tests from plain cargo test; (2) add stateful/sequence proptests for NarinfoCache (install/evict/corrupt-sidecar/restart), PeerHoldings (out-of-order generations, store_quiet flips, peer churn), and BoundedRawPeer (arbitrary chunk splits, mid-body stall/continuation offsets, byte-identity under VerifiedRawBody); (3) wire cargo-deny (licenses/advisories/bans, covering workspace + fuzz/) and a cargo-geiger unsafe baseline check into FAST CI, plus optional BROAD-tier Miri (pure crates) and TSan (ServeGate/InflightMeter/proc-supervisor).
<!-- SECTION:DESCRIPTION:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at ae32a09 (merge of 31a606d). Added 7 stateful/sequence proptest properties across PeerHoldings (fabric-libp2p/src/holdings.rs: multi-peer Exact/Bloom Full+Delta+retain churn, restart-resync, known_custom_store veto, zero false negatives), VerifiedRawBody/BoundedRawPeer (daemon-core/src/raw_fallback.rs: arbitrary chunk splits, 1-byte corruption rejection, mid-body upstream continuation at arbitrary offsets), and NarinfoDiskCache (daemon-core/src/narinfo_cache.rs: positive/negative install/invalidate/restart/corrupt-sidecar/oversized-file bounds). Added FAST source guard scripts/check-proptest-cases.py (--self-test + wired into Justfile 'just check-proptest' and both GitHub/GitLab CI). Verified at PROPTEST_CASES=256 (daemon-core 15/15, peer-fabric 8/8, fabric-libp2p 2/2) and full gates (92 suites, 1362 passed, 0 failed). Honest residual: cargo-geiger is not in the pinned dev shell, and extending cargo-deny to fuzz/ needs an explicit NCSA license decision for libfuzzer-sys.
<!-- SECTION:FINAL_SUMMARY:END -->
