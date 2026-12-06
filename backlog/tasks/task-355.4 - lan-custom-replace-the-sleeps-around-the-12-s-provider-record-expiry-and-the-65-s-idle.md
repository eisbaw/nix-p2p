---
id: TASK-355.4
title: >-
  lan-custom: replace the sleeps around the 12 s provider-record expiry and the
  65 s idle
status: To Do
assignee: []
created_date: '2026-12-06T21:13:00Z'
labels:
  - e2e
  - tests
dependencies: []
parent_task_id: TASK-355
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
From TASK-355 (timeout sweep, MR !5, 93f9ca93): a deadline that IS the claim under test, so it was not raised. Under fanned-out CI on the shared ci-nix runner it can fail a healthy run. lan-custom sleeps 15 s past a 12 s provider-record expiry and idles 65 s before the first custom lookup.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Expiry is observed (record gone) rather than assumed after a sleep
- [ ] #2 The idle period is driven by an observable state or justified in a comment
<!-- AC:END -->
