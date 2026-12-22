---
id: TASK-559
title: >-
  Avoid redundant upstream continuation when a peer NAR frame has already
  arrived
status: Done
assignee: []
created_date: '2026-12-22T12:30:00Z'
updated_date: '2026-12-22T21:42:00Z'
labels: []
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm on HEAD. In raw_fallback.rs the duration includes the incoming frame but the progress projection excludes its bytes. The last peer frame can be discarded to start an upstream fetch. TASK-398 covered waiting for EOF, not this earlier decision.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Demonstrate the redundant origin lookup on the last verified peer frame with deterministic timing before fixing.
- [x] #2 Count the arrived bytes in the speed estimate, preserve the true continuation offset, integrity and stall bounds, and measure in paired GitLab VMs.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Red 48195 on 5bef0388 made a redundant lookup with the entire NAR received. 48455 green on 80ac67ae. Broad rate projection adjustment rejected. GitLab job 48551 full cold/warm 15851/12713 to 14783/12190 ms and restarted 14807/13150 to 14419/12765 ms. Repeat 48640 full cold/warm 14838/13493 to 14299/22347 and restarted 13792/13984 to 15637/24541 ms. Full warm GETs fell from 8 to 2 while restarted warm rose from 9 to 19. Both artifacts kept. Narrow to exact completion only and leave partial-frame rate decisions unchanged.

Merged !78 at d21e0467 after restricting the optimization to an exact final frame. 48809 passed the new test and trickling-peer control. VM job 48905 was mixed, 49045 failed the offload threshold on the candidate and 49323 failed it on the baseline. Pooled six trials per scenario across lower-start-load jobs 49321 and 49532. Full cold 14660 to 14584 ms, warm 13172.5 to 13182 ms, restarted cold 17011.5 to 13934.5 ms, warm 13206.5 to 13432.5 ms. Median upstream GETs respectively 16.5 to 3, 11 to 4, 22.5 to 2, 5 to 0. No consistent warm timing win. Baseline runs first. Runner and fallback variability limit attribution.
<!-- SECTION:NOTES:END -->
