---
id: TASK-356
title: >-
  Flaky under load:
  shipped_store_announce_carries_verified_content_and_refuses_quarantined
  (quorum failed; needed 1 peers)
status: To Do
assignee: []
created_date: '2026-12-06T16:12:00Z'
labels: []
dependencies: []
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
daemon-libp2p/tests/store_supply_provision.rs announces right after build_libp2p_provider_source returns. Under host load the first put fails at once with 'publication substrate unreachable: the quorum failed; needed 1 peers' (the bootstrap is not yet a usable put peer). Seen in CI (MR !5 pipeline 1179, job 8721; the retry passed) and reproduced locally: 6 of 30 runs fail with a 28-worker CPU hog on 14 threads, 0 of 30 idle. A readiness race, not a timeout: decide whether the test should wait for a routable peer before announcing, or whether announce_store_provisions should retry a quorum failure as the daemon's own announce loop does (compare TASK-354).
<!-- SECTION:DESCRIPTION:END -->
