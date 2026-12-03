---
id: TASK-327
title: Remove the iroh backend and the composite daemon binary
status: Done
assignee: []
created_date: '2026-12-03T19:34:00Z'
updated_date: '2026-12-03T21:05:00Z'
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
- [x] #1 fabric-iroh/, daemon/, vendor/iroh and iroh-only scripts/recipes are gone; no iroh crate in Cargo.lock
- [x] #2 Non-iroh integration tests from daemon/tests still run (moved to another crate) or are listed as dropped with a reason
- [x] #3 flake packages, nixos module doc and VM tests use daemon-libp2p; nix flake check evaluates
- [x] #4 fmt, clippy -D warnings and workspace tests pass
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Removed fabric-iroh, the composite daemon crate (iroh bins/examples, transport_fetch/iroh bridges), vendor/iroh and its [patch]; Cargo.lock has no iroh crate (cargo tree -i iroh fails). Non-iroh daemon/tests moved to daemon-core/tests (core-only + common/ + golden/) and daemon-libp2p/tests (libp2p_* serving paths); iroh-only tests deleted. daemon-libp2p gained the rewrite-narinfo filter (keeps check-rewrite-realnix). flake: packages.daemon aliases daemon-libp2p; iroh checks/evidence images removed; nix flake check --no-build passes. e2e harness runs /bin/daemon-libp2p, iroh Pod + s6-* removed; just profile refuses its iroh arms (re-port + mDNS kad-client question: TASK-330). Iroh evidence scripts/artifacts/docs and Justfile recipes removed. fmt, clippy -D warnings, workspace tests (1125 pass), just lint, python self-tests green. Not run: podman e2e and VM tests. Resurrect from 6868d31.
<!-- SECTION:FINAL_SUMMARY:END -->
