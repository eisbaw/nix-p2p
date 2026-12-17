---
id: TASK-421
title: SEC-11 Keep custom hashes private in mixed LAN pools with keyless peers
status: In Progress
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-17T14:35:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. daemon-libp2p/src/lan_metadata.rs StoreBackedHoldings lists all store names with empty custom set. Check whether fabric-libp2p/src/holdings.rs known_custom_store lets an honest keyless consumer override a custom producer. Related TASK-378 and TASK-412.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [ ] #2 If confirmed, address the root cause. Exercise a delayed signing producer, keyless holder and third consumer. Assert zero origin requests for custom hashes and retain public fallback.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. A keyless copy disclosed a custom hash when a signing producer was slow. A certified producer now takes precedence. Verify three-node origin logs before closure.
<!-- SECTION:NOTES:END -->
