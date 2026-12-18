---
id: TASK-412
title: SEC-02 Prevent forged LAN holdings from suppressing public fallback
status: Done
assignee: []
created_date: '2026-12-17T13:35:00Z'
updated_date: '2026-12-18T11:22:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. holdings.rs known_custom_store drives lan_metadata.rs narinfo_race. A sole claimant can mark public paths custom with exact or saturated Bloom sets and withhold metadata.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [x] #2 If confirmed, address the root cause. Test a silent dishonest holder against a public origin. Preserve availability and TASK-378 custom hash privacy using origin logs.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. A saturated unsigned filter suppressed a public 200. Only peers certified by a trusted LAN key now classify custom hashes. Check mixed-version deployment and origin logs before closure.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. With a silent peer and an unsigned saturated Bloom filter, the loopback origin logged the public GET and served 200. Separate trusted custom hash controls preserve privacy.
<!-- SECTION:NOTES:END -->
