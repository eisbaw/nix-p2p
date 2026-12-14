---
id: TASK-265
title: >-
  Bump libp2p/hickory-proto to clear RUSTSEC-2026-0118/0119 (blocked by
  MSRV-aware resolution)
status: Done
assignee: []
created_date: 2026-08-19 14:03
updated_date: '2026-12-05T16:58:00Z'
labels: []
dependencies: []
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
just audit ignores RUSTSEC-2026-0118 + -0119 (hickory-proto 0.25.2, DoS-class, dnssec feature not enabled + encode over our own bounded mDNS records) pending an upstream bump. The fix rides hickory-proto 0.26.1, which requires libp2p past 0.56 (libp2p 0.56 pins hickory ^0.25 via libp2p-mdns 0.48 + libp2p-dns 0.44). BLOCKER discovered on TASK-260: the workspace resolves MSRV-aware to rustc 1.83.0-compatible (nix toolchain is 1.97.1), so rewriting Cargo.lock to bump hickory drags ~14 collateral downgrades (syn MAJOR downgrade, windows-sys, socket2). Resolve the MSRV mechanism (rust-version pin / resolver.incompatible-rust-versions) FIRST, then bump. Re-run just audit; remove the two ignores from deny.toml when green.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 libp2p/hickory bumped so hickory-proto >= 0.26.1 with NO collateral major downgrades (syn/windows-sys/socket2 stable)
- [x] #2 RUSTSEC-2026-0118 and -0119 ignores removed from deny.toml; just audit rc=0 without them
- [x] #3 MSRV-resolution mechanism documented so the downgrade trap does not recur
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Done on branch ci-green: libp2p 0.56 -> 0.57.1 (hickory-proto 0.26.4, curve25519-dalek 5.1.0 only, ed25519-dalek 3). MSRV trap root cause: vendor/libp2p-stream (a workspace member) declared rust-version 1.83.0, which the v3 resolver used as the workspace MSRV; it is dropped (documented in vendor/libp2p-stream/README.md), so the resolver targets the pinned 1.97.1 toolchain. No major downgrades; wasm-only wasm-bindgen/js-sys and futures-timer 3.0.4->3.0.3 move down because libp2p-swarm 0.48 pins wasm-bindgen-futures =0.4.58. deny.toml ignore = []; just audit passes.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
libp2p 0.57.1 / hickory-proto 0.26.4; vendored libp2p-stream rust-version dropped so the v3 resolver targets the pinned toolchain; deny.toml ignore = []; just audit rc=0.
<!-- SECTION:FINAL_SUMMARY:END -->
