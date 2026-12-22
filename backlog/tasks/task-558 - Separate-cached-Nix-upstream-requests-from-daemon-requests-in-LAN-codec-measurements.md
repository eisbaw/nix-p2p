---
id: TASK-558
title: >-
  Separate cached Nix upstream requests from daemon requests in LAN codec
  measurements
status: In Progress
assignee: []
created_date: '2026-12-22T07:33:00Z'
updated_date: '2026-12-22T07:33:00Z'
labels:
  - performance
  - benchmark
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm on HEAD before fixing. GitLab job 45528 showed 28 direct Nix GETs and 1 daemon GET counted together as 29 upstream GETs in a warm FAST(1) trial. Identical direct totals after the last cold run suggest cached routes. Distinguish requests by requester and check whether direct paths repeat without exposing URLs.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Red-first tests for split counts and bytes, including changed paths with identical totals.
- [ ] #2 Keep aggregate totals and show direct Nix versus daemon measurements and evidence of repeated warm requests in codec VM output. Check archived data and fresh GitLab VM results.
<!-- AC:END -->
