---
id: TASK-454
title: SEC-38 Reject daemon upstream self-loops even with relay disabled
status: Done
assignee: []
created_date: '2026-12-17T23:33:00Z'
updated_date: '2026-12-18T04:27:00Z'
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
- [x] #2 If confirmed, fix with a failing regression first. Evaluate self-port and relay-port configurations with relay on and off. Reject active listener loops and permit unrelated upstream on a disabled relay port.
- [x] #3 Re-confirm SEC-38 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Test daemon and relay self loops and a disabled relay control.
- [x] #5 Re-confirm SEC-38 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #6 If confirmed, fix with a failing regression first. Reject mapped ::ffff:127.0.0.1 and ::ffff:7f00:1 loopbacks on active listeners and retain unrelated remote controls.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 57bf89a in GitLab pipeline 1340 before remediation. Run just script check-nixos-substituters. Job 21006 accepted the disabled-relay loopback self-reference.

SEC-38 review at 77d9387. Cover bare authorities and unspecified loopback routes. Upstream parsing accepts bare 127.0.0.1:8082 and Linux reaches local listeners via 0.0.0.0. Existing assertions miss both.

Reconfirmed at HEAD 33e9f7a before fixing. GitLab 1349 job 22015 accepted bare 127.0.0.1:8082. parse_authority accepts bare local addresses and the Nix assertion only covers explicit schemes and omits the unspecified IPv4 address.

SEC-38 additional case at HEAD 33e9f7a. getent ahostsv4 resolves both 2130706433 and 0x7f000001 to 127.0.0.1. The existing loopback assertion admits both. Include numeric aliases at active ports in the regression.

SEC-38 review at 99f5d25. Guard IPv4-mapped IPv6 upstream authorities. upstream.rs rsplit accepts unbracketed IPv4-mapped IPv6. Nix listener regex omits mapped addresses.

Reconfirmed at HEAD 2dc3602 before fixing. GitLab 1353 job 22408. Mapped IPv6 authority pointing to 127.0.0.1:8082 passed assertions.

GitLab pipeline 1356 passed all 114 scheduled jobs on 2491e75, including cargo-test 22768. Nix assertions passed for active ports, numeric aliases and IPv4-mapped hosts. DNS aliases remain an operator responsibility.
<!-- SECTION:NOTES:END -->
