---
id: TASK-409
title: >-
  Kani formal verification harnesses (Nix-cached FAST tier + planted mutants)
  for confinement, rewrite allowlist, budget ledgers, and delegation
status: To Do
assignee: []
created_date: '2026-12-16T22:42:00Z'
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
