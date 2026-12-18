---
id: TASK-454
title: SEC-38 Reject daemon upstream self-loops even with relay disabled
status: In Progress
assignee: []
created_date: '2026-12-17T23:33:00Z'
updated_date: '2026-12-18T00:49:00Z'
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
- [x] #1 Re-confirm SEC-38 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #2 If confirmed, fix with a failing regression first. Evaluate self-port and relay-port configurations with relay on and off. Reject active listener loops and permit unrelated upstream on a disabled relay port.
- [ ] #3 Re-confirm SEC-38 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #4 If confirmed, fix with a failing regression first. Test daemon and relay self loops and a disabled relay control.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 57bf89a in GitLab pipeline 1340 before remediation. Run just script check-nixos-substituters. Job 21006 accepted the disabled-relay loopback self-reference.

SEC-38 review at 77d9387. Cover bare authorities and unspecified loopback routes. Upstream parsing accepts bare 127.0.0.1:8082 and Linux reaches local listeners via 0.0.0.0. Existing assertions miss both.
<!-- SECTION:NOTES:END -->
