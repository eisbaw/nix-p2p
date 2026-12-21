---
id: TASK-552
title: Measure keyless LAN delivery parity across supplier restarts in NixOS VMs
status: Done
assignee: []
created_date: '2026-12-21T14:28:00Z'
updated_date: '2026-12-21T17:48:00Z'
labels:
  - lan-share
  - performance
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Reconfirm current HEAD first. Extend TASK-340 with paired keyless and signing-enabled controls and provider restart. Prior evidence GitLab jobs 42368, 42494, 42515.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Measure direct, full and restarted cold and warm with the same workload and report peer use and upstream bytes.
- [x] #2 Compare keyless with signing enabled and investigate any repeatable regression.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Job 42925 failed before implementation. At 3c8eea25 jobs 43334 and 43337 passed, 182 paths per realization. Medians in seconds for cold/warm follow in job order. Keyless direct 23.972/23.073 and 23.738/23.059, full 14.600/12.612 and 15.241/12.053, restarted 13.818/12.052 and 13.466/12.399. Signing direct 23.810/22.990 and 23.876/23.130, full 15.215/13.549 and 14.971/13.854, restarted 15.136/13.153 and 14.572/12.650. Keyless median peer serves full 161/173 and 182/182, restarted 174/181 and 180/181. Median upstream NAR MB direct 197.54, keyless full 69.25/10.64 and 0/0, restarted 8.46/0.40 and 0.38/1.25. Signing full 0/20.66 and 0.23/0, restarted 0/5.53 and 3.92/19.34. First cold restart outlier had 29 provider discoveries, no supplier limit declines and 154 origin requests. Repeat saw only 0-3. Cold half gap narrowed from 24% to 3%. No consistent full-store transfer penalty. Keyless pre-service revalidation adds about one second to restart readiness in both comparisons.
<!-- SECTION:NOTES:END -->
