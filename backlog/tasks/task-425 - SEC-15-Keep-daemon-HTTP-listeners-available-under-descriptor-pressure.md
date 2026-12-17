---
id: TASK-425
title: SEC-15 Keep daemon HTTP listeners available under descriptor pressure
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
Static review of 6f34981. Re-confirm against current HEAD before fixing. Check daemon-core/src/server.rs accept error propagation and observ.rs admin admission against proc-supervisor task limits and nixos/nix-p2p.nix LimitNOFILE. Related TASK-120.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [ ] #2 If confirmed, address the root cause. Use an isolated low descriptor limit and stalled clients. Verify bounded admission, descriptor headroom and recovery without process restart on cache and enabled admin listeners.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. Descriptor exhaustion terminated the daemon. A child limited to 64 descriptors now recovers. Verify the admin surface under sustained pressure separately.
<!-- SECTION:NOTES:END -->
