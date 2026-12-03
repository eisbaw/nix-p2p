---
id: TASK-318
title: >-
  live_overhead.py: validate the private store path before --delete
  --ignore-liveness
status: To Do
assignee: []
created_date: '2026-12-03T19:12:00Z'
labels:
  - hardening
  - tooling
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
scripts/live_overhead.py:284-290 (realise_once) runs 'nix-store --store WORKDIR/store-<arm> --delete --ignore-liveness' on every listed entry without resolving the path: a relative --workdir is passed as a relative store URI, and a symlinked store-<arm> redirects deletion into another store. Also store_entries can include *.lock files that are not store paths. Source: 2026-12-03 multi-model review (gpt/argon/opus) of uncommitted TASK-303 follow-up changes on top of 9bf30c8. (all 3; gpt rated critical).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Store path is resolved, absolute, inside the resolved workdir, and not a symlink, checked before any delete
- [ ] #2 The store is passed explicitly as local?root=<abs>
- [ ] #3 Non-store-path entries (e.g. .lock) are not passed to --delete
<!-- AC:END -->
