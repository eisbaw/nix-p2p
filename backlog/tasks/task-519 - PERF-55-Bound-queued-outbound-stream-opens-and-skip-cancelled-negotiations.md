---
id: TASK-519
title: PERF-55 Bound queued outbound stream opens and skip cancelled negotiations
status: Done
assignee: []
created_date: '2026-12-18T16:46:00Z'
updated_date: '2026-12-18T19:19:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Inbound burst handling in TASK-517 and PERF-54 is separate. Each cloned outbound sender grants a queue slot, and Handler processes expired requests serially.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [x] #2 Regression for cancelled entries before live request and bounded admission across sender clones, preserve exact connection and dial-failure behavior
- [x] #3 Local WouldBlock must not mark the peer unhealthy or trigger a replacement dial
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 5842914. Cloned senders bypass the intended queue bound and cancelled opens still negotiate.

Red at 4ed4b38, GitLab job 30320. 256 queued instead of 64, expired request negotiated first.

Reconfirmed at 10f786b. New local queue refusals enter the existing transport error path. Cover caller behavior before landing PERF-55.

GitLab 30563 on a6cbaf7. Both queue tests passed. Local saturation triggered peer backoff and fresh dial eligibility.

Reconfirmed at 0f49865. Apply the existing full-push cooldown after local queue refusal.

GitLab 30806 red on 26ff50e. Both healthy peer controls passed but unacknowledged full sets retried every tick.

Reconfirmed at 50e5098. A full Bloom refresh can have a nonzero previous ACK and still be smaller than 64 KiB.

GitLab 31049 at 8f89401. Full Bloom refresh retried on next tick.

GitLab 31084 on 0b639af. Both queue saturation and full refresh controls passed. All 121 jobs of pipeline 1427 passed including paired tournament 31167.
<!-- SECTION:NOTES:END -->
