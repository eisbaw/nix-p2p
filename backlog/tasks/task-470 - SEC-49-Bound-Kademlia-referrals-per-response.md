---
id: TASK-470
title: SEC-49 Bound Kademlia referrals per response
status: Done
assignee: []
created_date: '2026-12-18T04:31:00Z'
updated_date: '2026-12-18T11:23:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at e77163e. Re-confirm against current HEAD before fixing. A single FindNode, GetProviders or GetValue closer peer list can induce hundreds of sequential dial attempts after fast failures. SEC-48 caps addresses per peer only.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-49 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Limit distinct closer peers before insertion and query processing. Exercise oversized replies and preserve provider results.
- [x] #3 Re-confirm SEC-68 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Use two simultaneous queries naming the same identity with distinct endpoints. Bound and deduplicate aggregated remote candidates and preserve routing priority.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 167b907 before fixing. GitLab 1360 job 23197 failed. 200 peers retained and dialed for one reply vs 20, provider list 21 vs 20.

GitLab pipeline 1361 passed all 114 scheduled jobs on acdb3e7, including cargo-test 23314. Confirmed 200-entry reply bound and per-list checks with custom replication, local and duplicate IDs.

SEC-68 review at f2bbb36. Bound aggregate Kademlia dial candidates across live queries. Individual remote lists are bounded but handle_pending_outbound_connection concatenates referrals for a single peer from every live query.

Reconfirmed at HEAD cc67478 before fixing. Two live queries contribute independent batches to a single dial. handle_pending_outbound_connection extends without an aggregate limit. The new test injects two batches of eight.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Regression reproduced in 27232. One dial shares a bounded remote referral list across simultaneous queries and keeps routing priority.
<!-- SECTION:NOTES:END -->
