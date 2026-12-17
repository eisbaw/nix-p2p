---
id: TASK-454
title: SEC-38 Reject daemon upstream self-loops even with relay disabled
status: To Do
assignee: []
created_date: '2026-12-17T23:33:00Z'
labels:
  - security
  - review-followup
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review at 2a51d95. Re-confirm against current HEAD before fixing. nixos/nix-p2p.nix only checks self-referential upstream URLs when the relay is enabled. A passthrough request can recurse into its own listener.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm SEC-38 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Evaluate self-port and relay-port configurations with relay on and off. Reject active listener loops and permit unrelated upstream on a disabled relay port.
<!-- AC:END -->
