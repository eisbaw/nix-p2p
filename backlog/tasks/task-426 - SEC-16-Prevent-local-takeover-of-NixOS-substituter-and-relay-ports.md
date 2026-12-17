---
id: TASK-426
title: SEC-16 Prevent local takeover of NixOS substituter and relay ports
status: In Progress
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-17T20:22:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. nixos/nix-p2p.nix configures preferred localhost HTTP listeners. Check whether an unprivileged user can bind the ports during daemon or relay downtime and observe store hashes. Signature enforcement remains relevant.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [ ] #2 If confirmed, address the root cause. Test service downtime and restart in a multi-user VM. Verify an unauthorized listener cannot receive substituter or relay requests and normal service resumes.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Re-confirmed at cb514df before remediation. GitLab routing VM job 19663 stopped both units and demonstrated that unprivileged alice could bind and listen on 127.0.0.1 ports 8082 and 8083 with SO_REUSEADDR. Control bind on port 0 succeeded. http://10.200.200.10/radix63/topics/nix-p2p/-/jobs/19663
<!-- SECTION:NOTES:END -->
