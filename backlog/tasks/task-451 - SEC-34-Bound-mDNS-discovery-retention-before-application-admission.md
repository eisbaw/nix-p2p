---
id: TASK-451
title: SEC-34 Bound mDNS discovery retention before application admission
status: Done
assignee: []
created_date: '2026-12-17T23:32:00Z'
updated_date: '2026-12-18T11:23:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2a51d95. Re-confirm against current HEAD before fixing. The pinned libp2p-mdns 0.49.0 behaviour records attacker-controlled addresses and TTLs before MdnsAdmission in fabric-libp2p/src/swarm.rs. TASK-257 and TASK-262 cover application routing.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm SEC-34 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #2 If confirmed, fix with a failing regression first. Flood discoveries with rotating identities and ports. Bound retained addresses per peer and in total, expiry, event batches and processing per poll. Exercise refresh and expiry.
- [x] #3 Re-confirm PERF-40 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Exercise serialized repeated targets within the receive size limit. Verify bounded expansion, distinct peers and correct expiration.
- [x] #5 Re-confirm PERF-44 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #6 If confirmed, fix with a failing regression first. Count records inspected using a wire-sized distinct-target packet. Preserve successful resolution and TTL ordering.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 57bf89a in GitLab pipeline 1340 before remediation. Run just cargo-test. The sec34 regression failed in job 21015.

GitLab pipeline 1354 passed all 114 scheduled jobs on a9f16f1, including cargo-test 22534. Remote TTL, bounded address retention and timed removal passed.

PERF-40 review at 886d6b8. Deduplicate repeated mDNS PTR targets before parsing addresses. The mDNS parser reparses matching TXT addresses for each identical PTR record and emits duplicate discoveries before downstream limits.

Reconfirmed at HEAD 8f07c18 before fixing. MdnsResponse creates a peer per PTR and reparses TXT for each match. The serialized fixture repeats an identical target up to 32 times.

PERF-44 review at 457c0af. Index mDNS additional records for distinct targets. Distinct compressed PTR targets with long shared suffixes trigger a full scan of all additional records each. Duplicate target deduplication alone leaves quadratic work.

Reconfirmed at HEAD fd58a9b before fixing. Distinct PTR targets still scan all additional records each. The new serialized regression counts visits at 1, 8 and 96 targets with 110 additional records.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Regression reproduced in 27359 and 27486. Serialized duplicate and distinct PTR controls verify longest TTL, mixed responses and a single pass over additional records.
<!-- SECTION:NOTES:END -->
