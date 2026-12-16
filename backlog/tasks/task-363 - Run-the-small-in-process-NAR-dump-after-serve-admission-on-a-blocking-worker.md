---
id: TASK-363
title: Run the small in-process NAR dump after serve admission, on a blocking worker
status: Done
assignee: []
created_date: '2026-12-14T23:39:00Z'
updated_date: '2026-12-16T11:24:00Z'
labels:
  - performance
  - lan-share
  - review-2026-12
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (Astra 6.2 #5). daemon-libp2p/src/store_probe.rs:45-75, daemon-core/src/nar_dump.rs:19-74, fabric-libp2p/src/nar.rs:1625-1633: CatalogProbe::probe calls small_store_path_nar (sync filesystem walk + reads up to 4 MiB) on an async worker, before the size check, upload admission and byte reservation; a request that ends Busy still does the full dump, and Memory sources skip the derive charge. Blocking the executor adds latency to every other request on that worker.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Probe returns an inert plan; the dump runs in spawn_blocking only after admission and charges one regeneration
- [x] #2 Test: a declined (Busy) serve performs zero filesystem production
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at e17c96f (commit f9f7169, resumed from a timed-out lane). The probe (Libp2pCatalogProbe) returns an INERT plan (store path + index-verified size, no file reads); the walk runs in spawn_blocking strictly AFTER admission, charging one regeneration of declared_size; size disagreement fails closed as SupplyFailed. The serialiser moved to peer-fabric/nar_dump (re-exported via daemon_core). Bite: a declined (Busy) serve performs ZERO filesystem production (counter-proven); a plan reads no file contents. 7 new tests incl. a byte-identical serve over real libp2p. Gates on the merged branch: 90 suites, 1300 passed, 0 failed.
<!-- SECTION:FINAL_SUMMARY:END -->
