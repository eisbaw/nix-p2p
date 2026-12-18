---
id: TASK-516
title: PERF-53 Ignore stale metadata transport failures after a newer peer reply
status: Done
assignee: []
created_date: '2026-12-18T15:14:00Z'
updated_date: '2026-12-18T16:44:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
PERF-52 covers RTT suspicion. A later error or full deadline uses the separate metadata backoff map and can still undo a successful response.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [x] #2 Reproduce old failure following a newer success. Serialize the update with the response and retain fresh backoff and identity bounds.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at 7812125. The independent backoff map still permits an older transport failure to suppress a peer after a newer metadata reply.

GitLab job 29955 at 69996c3 showed that an older failed stream erased a newer successful reply.

GitLab 30077 on 7e6952b passed. The old transport failure no longer overrides a newer answer. Fresh failure backoff still applies.
<!-- SECTION:NOTES:END -->
