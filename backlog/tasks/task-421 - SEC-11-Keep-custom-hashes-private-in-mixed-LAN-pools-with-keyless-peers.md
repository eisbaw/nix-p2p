---
id: TASK-421
title: SEC-11 Keep custom hashes private in mixed LAN pools with keyless peers
status: Done
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-18T11:23:00Z'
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
- [x] #2 If confirmed, address the root cause. Exercise a delayed signing producer, keyless holder and third consumer. Assert zero origin requests for custom hashes and retain public fallback.
- [x] #3 Re-confirm SEC-60 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Exercise a certified full push at unsigned saturation. Preserve certified state, aggregate and peer limits, refuse invalid proofs without eviction and verify that custom lookups do not contact upstream.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. A keyless copy disclosed a custom hash when a signing producer was slow. A certified producer now takes precedence. Verify three-node origin logs before closure.

SEC-60 review at 145528d. Prevent unsigned holdings from crowding out authenticated privacy state. Unsigned peers can occupy all 64 slots, permanently rejecting a certified provider and leaving its custom hashes unprotected. PERF-31 addresses selection after admission.

Reconfirmed at HEAD e62098b before fixing. Both capacity checks reject new certified pushes after 64 anonymous peers claim slots. MR !24 exercises proof, budget and origin controls at saturation.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Regression reproduced in 27358. The mixed-key pool preserves private metadata under unsigned peer saturation and does not consult the public origin.
<!-- SECTION:NOTES:END -->
