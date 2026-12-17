---
id: TASK-426
title: SEC-16 Prevent local takeover of NixOS substituter and relay ports
status: To Do
assignee: []
created_date: '2026-12-17T13:42:00Z'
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
- [ ] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [ ] #2 If confirmed, address the root cause. Test service downtime and restart in a multi-user VM. Verify an unauthorized listener cannot receive substituter or relay requests and normal service resumes.
<!-- AC:END -->
