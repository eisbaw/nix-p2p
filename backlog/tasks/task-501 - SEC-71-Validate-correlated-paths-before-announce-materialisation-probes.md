---
id: TASK-501
title: SEC-71 Validate correlated paths before announce materialisation probes
status: Done
assignee: []
created_date: '2026-12-18T12:24:00Z'
updated_date: '2026-12-18T12:48:00Z'
labels:
  - security
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Untrusted correlated StorePath can reach synchronous metadata calls before validation in GrowWorker. TASK-77 covers budget only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm against current HEAD before fixing
- [x] #2 Test and enforce lexical store validation before probing and move valid materialisation probes off the async worker
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 2b85ed1 in daemon-libp2p/src/lib.rs GrowWorker::grow sync poll before eligible_provisions.

Red at cf2cdd3 in GitLab cargo-test 28539. 240 probes on the out-of-store decoy. Valid path ran metadata on the same thread as the async executor.

Fixed at 44c8f7d. GitLab cargo-test 28782 on e504a1e passed the invalid correlation and off-worker metadata probe tests. The combined job includes separate intentionally failing regressions for the next round.
<!-- SECTION:NOTES:END -->
