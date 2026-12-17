---
id: TASK-427
title: SEC-17 Restrict internal TCP destinations from public Mainline discovery
status: In Progress
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-17T14:35:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. Trace untrusted get_peers results from mainline-rendezvous/src/lib.rs into daemon-libp2p/src/mainline_bootstrap.rs dial_multiaddr. Check opt-in public rendezvous for internal TCP attempts.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [ ] #2 If confirmed, address the root cause. Test loopback, private and link-local results in an isolated network. Verify public discovery blocks unintended internal dials while explicitly local fixtures remain usable.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. Public discovery produced a TCP dial for 127.0.0.1. Non-public results are now rejected and the isolated loopback integration test passes.
<!-- SECTION:NOTES:END -->
