---
id: TASK-558
title: >-
  Separate cached Nix upstream requests from daemon requests in LAN codec
  measurements
status: Done
assignee: []
created_date: '2026-12-22T07:33:00Z'
updated_date: '2026-12-22T11:07:00Z'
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
- [x] #1 Red-first tests for split counts and bytes, including changed paths with identical totals.
- [x] #2 Keep aggregate totals and show direct Nix versus daemon measurements and evidence of repeated warm requests in codec VM output. Check archived data and fresh GitLab VM results.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed in 45528. Three red reporter cases passed after splitting counters. Archived jobs 45385 and 45528 replayed with path matches blank. In fresh job 47720 release full, all three warm Nix request fingerprints matched the three direct Nix GETs of the last cold run. In 47730 LZ4 128 KiB restarted, direct Nix GETs instead varied 112/0/69 after zero in the last cold run. Direct Nix requests may reflect more than cached choices. Requester classification uses the existing User-Agent heuristic. Medians are independent.

Retained GitLab artifacts without expiry. 47512 swept 95 settings. LZ4 FAST(4) 64/128/1024 KiB encode 389/416/404 MiB/s, payload 558.55/568.56/558.80 MiB. Isolated 128 KiB VMs reduced queue depth to preserve the handoff cap. Full warm/restarted warm medians ms for 47720 then 47730: release 14441/12550 and 11960/11610, LZ4 128 KiB 11829/13278 and 11759/21045, Zstd 1 128 KiB 15552/11387 and 13712/13630, Zstd 1 64 KiB 11382/10968 and 11076/10515. No consistent advantage to larger leaves. Zstd 1 64 KiB is promising but used more supplier CPU and ran last both times. Compare earlier 45385 and 45528 before changing defaults.
<!-- SECTION:NOTES:END -->
