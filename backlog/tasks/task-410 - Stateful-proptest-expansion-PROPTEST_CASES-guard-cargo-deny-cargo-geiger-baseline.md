---
id: TASK-410
title: >-
  Stateful proptest expansion + PROPTEST_CASES guard + cargo-deny/cargo-geiger
  baseline
status: To Do
assignee: []
created_date: '2026-12-16T22:42:00Z'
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
