---
id: TASK-26
title: 'e2e harness: concurrent-run port/label isolation (CI robustness)'
status: Done
assignee: []
created_date: 2026-08-08 10:14
updated_date: '2026-12-05T15:58:00Z'
labels:
  - wave2
dependencies:
  - TASK-5
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Deep-gate follow-up (task-5, qa+codex): concurrent just e2e runs collide on global podman ports/labels. Fails nonzero (not false-green) so not gate-breaking, but blocks parallel CI. Namespace ports and pod labels per-run (pid/uuid).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Two just e2e runs in parallel do not collide; each isolates ports and pod labels
- [x] #2 e2e-clean only removes the invoking run label
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
task-13 triage (KEEP, CI-robustness): e2e harness concurrent-run port/label isolation is a CI-parallelism concern, not a wave-1 correctness finding. task-13's matrix/boundary scenarios reuse the single-runner Pod seam and pass; concurrent-run isolation is orthogonal. Kept as an explicit task; reclassified deferred-finding -> wave2.

Done for CI parallelism (resource_group removed from .gitlab-ci.yml). Shared state found and fixed: (1) cleanup_pods() filtered on one global label and ran at run start, between scenarios and at exit, so any run tore down every other run's pods; (2) fixed pod/container/network names with rm-first by name; (3) fixed host ports; (4) fixed podman subnets (10.211.31-35/24, 203.0.113.0/24) which podman refuses to create twice; (5) the e2e image was loaded under a mutable :latest and retagged, racing a concurrent load of another build. Now: NIX_P2P_E2E_RUN_ID becomes the label value (key nix-p2p-e2e kept for the blanket sweep) and suffixes every name; cleanup defaults to the run's label; --clean is run-scoped when the env is set, a blanket sweep + prune otherwise (no separate --all flag); NIX_P2P_E2E_HOST_PORT_BASE per run (CI: 28000 + 100*CI_CONCURRENT_ID); the fixed subnets are taken under a host-wide flock (address_plan_lock) that also reclaims a dead run's network; the flake image has no fixed tag. Unset env = the single default run, named and labelled as before. Verified: three concurrent runs (two running substituter-errors + libp2p-lan-share-isolation-bridge, a third finishing and cleaning mid-way) all PASS, lock wait + stale-network reclaim observed, scoped e2e-clean left another run's pod alone. Same finding as archived TASK-27.
<!-- SECTION:NOTES:END -->
