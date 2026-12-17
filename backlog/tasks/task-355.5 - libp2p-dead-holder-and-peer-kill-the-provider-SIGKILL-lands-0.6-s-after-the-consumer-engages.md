---
id: TASK-355.5
title: >-
  libp2p dead-holder and peer-kill: the provider SIGKILL lands 0.6 s after the
  consumer engages
status: Done
assignee: []
created_date: '2026-12-06T21:13:00Z'
updated_date: '2026-12-17T07:04:00Z'
labels:
  - e2e
  - tests
dependencies: []
parent_task_id: TASK-355
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
From TASK-355 (timeout sweep, MR !5, 93f9ca93): a deadline that IS the claim under test, so it was not raised. Under fanned-out CI on the shared ci-nix runner it can fail a healthy run. libp2p-dead-holder / peer-kill kill the provider 0.6 s after the consumer engages; under load the transfer may not be mid-flight yet, or already done.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 The kill is triggered by an observed mid-transfer state (as crash-kill-mid-nar now does with the testproxy hold), not a fixed delay
- [ ] #2 The scenario still proves the consumer recovers from a dead holder
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at ddccf35 (merge of 118e9ee). Replaced the blind 0.6s post-engage sleep in libp2p peer-kill e2e with an observed provider dump trigger so SIGKILL reliably lands mid-flight under load.
<!-- SECTION:FINAL_SUMMARY:END -->
