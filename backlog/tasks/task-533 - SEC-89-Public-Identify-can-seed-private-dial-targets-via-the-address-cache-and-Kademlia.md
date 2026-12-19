---
id: TASK-533
title: >-
  SEC-89 Public Identify can seed private dial targets via the address cache and
  Kademlia
status: Done
assignee: []
created_date: '2026-12-19T16:24:00Z'
updated_date: '2026-12-19T17:04:00Z'
labels:
  - security
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm on current HEAD before fixing. Public Identify can seed private dial targets via the address cache and Kademlia. Verify that untrusted addresses cannot cause pre-authentication private egress.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm against current HEAD with failing tests before implementation
- [x] #2 Reject internal targets while retaining legitimate public discovery and explicit LAN connections
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed before fixing in MR !57. Red GitLab job 37431 showed a cache of 100 and an accepted loopback Identify advertisement. Disabled the independent cache and restricted public sources by exact connection provenance. Focused and namespace tests passed on c62e8cce in job 37515.
<!-- SECTION:NOTES:END -->
