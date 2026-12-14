---
id: TASK-363
title: Run the small in-process NAR dump after serve admission, on a blocking worker
status: To Do
assignee: []
created_date: '2026-12-14T23:39:00Z'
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
- [ ] #1 Probe returns an inert plan; the dump runs in spawn_blocking only after admission and charges one regeneration
- [ ] #2 Test: a declined (Busy) serve performs zero filesystem production
<!-- AC:END -->
