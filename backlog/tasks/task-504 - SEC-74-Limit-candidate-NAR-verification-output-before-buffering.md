---
id: TASK-504
title: SEC-74 Limit candidate NAR verification output before buffering
status: Done
assignee: []
created_date: '2026-12-18T12:51:00Z'
updated_date: '2026-12-18T16:44:00Z'
labels:
  - security
  - performance
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Verifying candidate paths collects unbounded nix-store stdout before checking the size. TASK-229 only covers estimated work for peer hold queries. SEC-73 protects the index after dumping.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [x] #2 Prove with a controlled overrun that the candidate ceiling is enforced while dumping, preserve exact-size verification and cleanup
- [x] #3 Re-confirm on current HEAD and enforce the producer ceiling during explicit provide-store startup before a large local path can exhaust memory
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at e504a1e. CommandNarDumper uses stdout_limit None for candidate verification, including when a size ceiling is already known.

GitLab job 28904 a1357bc passed the 4 KiB control but the oversized producer completed all 4 MiB. Enforce the caller limit during production.

GitLab job 29026 at 17c3c73 passed the exact-size and early producer-stop regression. This bounds candidate verification, not every unrelated dump caller.

Reopened at 7812125. The announce candidate fix is green but explicit startup still calls unbounded hold before checking the per-NAR serve limit. Operator-selected paths only.

GitLab job 29955 at 69996c3 showed the 4 MiB producer completed before the 4 KiB explicit startup bound rejected it.

GitLab 30077 on 7e6952b passed. The explicit startup test stopped oversized output and accepted the exact limit.
<!-- SECTION:NOTES:END -->
