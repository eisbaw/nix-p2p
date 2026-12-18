---
id: TASK-318
title: >-
  live_overhead.py: validate the private store path before --delete
  --ignore-liveness
status: Done
assignee: []
created_date: '2026-12-03T19:12:00Z'
updated_date: '2026-12-18T05:29:00Z'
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
- [x] #1 Store path is resolved, absolute, inside the resolved workdir, and not a symlink, checked before any delete
- [x] #2 The store is passed explicitly as local?root=<abs>
- [x] #3 Non-store-path entries (e.g. .lock) are not passed to --delete
- [x] #4 Re-confirm SEC-37 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #5 If confirmed, fix with a failing regression first. Use disposable directories and mocked commands. Reject nested links before deletion and either safely encode or refuse URI special characters. Preserve safe roots.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
SEC-37 review at fde1e3c. Prevent nested symlink and URI redirection when deleting benchmark paths. scripts/live_overhead.py checks the top arm directory but follows nested nix links and interpolates raw query delimiters in local store roots.

Reconfirmed at HEAD 57bf89a in GitLab pipeline 1340 before remediation. Run just script test_live_overhead. Both nested symlink and URI cases failed in job 21029 with mocked commands.

GitLab 1359 passed all scheduled jobs at e77163e. test_live_overhead checks explicit local root, path filtering, absolute containment, nested symlink and URI rejection before deletion.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at c445139 (merge of 475ede7): realise_once resolves the private store once (Path.resolve, symlink refused, absolute local?root= URI) and store_entries passes only well-formed /nix/store/<hash>-<name> paths (lock files excluded explicitly). 5 unit tests in scripts/test_live_overhead.py, all passing (run direct, 5/5).
<!-- SECTION:FINAL_SUMMARY:END -->
