---
id: TASK-322
title: Investigate iroh_daemon_shutdown startup timeouts
status: Done
assignee: []
created_date: '2026-12-03T19:12:00Z'
updated_date: '2026-12-03T20:59:00Z'
labels:
  - testing
  - flaky
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
cargo test -p daemon --test iroh_daemon_shutdown: sigterm_restarts_same_identity_and_fixed_port_without_descendants and sigterm_cancels_and_reaps_an_active_product_helper_before_restart fail at daemon/tests/iroh_daemon_shutdown.rs:140 (5 s startup deadline). Reviewers judge it environmental (iroh-only daemon; changed libp2p code not on that path; suspects narinfo cache init without --no-narinfo-cache and 128 MiB helper hashing under load). Not confirmed. Source: 2026-12-03 multi-model review (gpt/argon/opus) of uncommitted TASK-303 follow-up changes on top of 9bf30c8..
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Rerun in isolation on an idle host and on HEAD without the working-tree changes; record the result
- [ ] #2 If environmental, make the startup deadline robust (or pass --no-narinfo-cache); if caused by code, fix it
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
obsolete: iroh removed in TASK-327
<!-- SECTION:FINAL_SUMMARY:END -->
