---
id: TASK-327
title: Remove the iroh backend and the composite daemon binary
status: In Progress
assignee: []
created_date: '2026-12-03T19:34:00Z'
updated_date: '2026-12-03T19:35:00Z'
labels:
  - refactor
  - iroh-removal
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Production runs only daemon-libp2p (both NixOS hosts); iroh is unused. Remove fabric-iroh/, the composite daemon/ crate (iroh+libp2p) and its iroh binaries/examples, vendor/iroh, iroh evidence scripts and Justfile recipes; repoint flake packages, NixOS module docs and VM tests to daemon-libp2p; keep non-iroh integration coverage by moving those tests.

RESURRECTION: the last commit with the iroh code is 6868d3134b3b72f50b4a1a93358ec0e584e124d2 (6868d31). To restore: git checkout 6868d31 -- fabric-iroh daemon vendor/iroh (plus Cargo.toml members, flake.nix, Justfile, scripts).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 fabric-iroh/, daemon/, vendor/iroh and iroh-only scripts/recipes are gone; no iroh crate in Cargo.lock
- [ ] #2 Non-iroh integration tests from daemon/tests still run (moved to another crate) or are listed as dropped with a reason
- [ ] #3 flake packages, nixos module doc and VM tests use daemon-libp2p; nix flake check evaluates
- [ ] #4 fmt, clippy -D warnings and workspace tests pass
<!-- AC:END -->
