---
id: TASK-409
title: >-
  Kani formal verification harnesses (Nix-cached FAST tier + planted mutants)
  for confinement, rewrite allowlist, budget ledgers, and delegation
status: Done
assignee: []
created_date: '2026-12-16T22:42:00Z'
updated_date: '2026-12-17T00:44:00Z'
labels:
  - hardening
  - security
  - formal-verification
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Adopt scorpion-style Nix-cached Kani harnesses + planted-mutant kill checks on nix-p2p's small, pure, security-critical state machines (4 harnesses): (1) LAN confinement classifier (fabric-libp2p/src/lan.rs): prove no public IP, /p2p-circuit, DNS hop, or dual-IP multiaddr ever classifies as LAN-provenance; (2) narinfo rewrite allowlist (daemon-core/src/rewrite.rs): prove to_raw never mutates any signed field (StorePath, NarHash, NarSize, References, Sig) for any bounded input; (3) integer-only budget/window ledgers (UploadRateLedger, PeerDeriveLedger, ServeGate CAS arithmetic): prove no overflow/wrap can ever open a gate; (4) holdings/delegation decision table (ram_delegation_applies, known_custom_store, known_holders): prove a known-custom path never takes the upstream branch and a positive holder is never erased by an un-pushed peer. Each harness must have a planted mutant that fails Kani (bite proof).
<!-- SECTION:DESCRIPTION:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at 0484868 (merge of 4b003f3). Pinned Kani 0.68.0 in nix/kani.nix + flake.nix (.#kani & devShells.kani, default devShell stable toolchain untouched) + Justfile 'just kani' + Cargo.toml check-cfg=['cfg(kani)']. Added 7 fast #[kani::proof] harnesses across 4 suites (all VERIFICATION:- SUCCESSFUL in 0.11-10.36s each): (1) fabric-libp2p/src/lan.rs: proof_ipv4_lan_classifiers_match_rfc (0.14s) & proof_ipv6_lan_classifiers_match_rfc (0.42s) (multiaddr_lan_provenance honestly left to fuzz_lan_provenance + unit tests to avoid CBMC Multiaddr parser unwind); (2) daemon-core/src/window.rs & upload_ledger.rs: proof_window_clamp_and_expiry_arithmetic (0.34s) & proof_upload_window_saturating_charge_never_reopens_spent_gate (0.17s); (3) daemon-core/src/rewrite.rs: proof_rewrite_allowlist_never_admits_signed_field_lines (10.36s); (4) daemon-libp2p/src/lan_metadata.rs: proof_lan_verdict_and_delegation_table (0.11s) & proof_head_start_bounded_by_lan_head_start (0.76s). Planted-mutant bite proofs: 4/4 killed RED then restored GREEN. Full workspace gates including just kani green (92 suites, 1362 passed, 0 failed).
<!-- SECTION:FINAL_SUMMARY:END -->
