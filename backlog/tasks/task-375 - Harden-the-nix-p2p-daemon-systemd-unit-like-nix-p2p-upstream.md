---
id: TASK-375
title: Harden the nix-p2p-daemon systemd unit like nix-p2p-upstream
status: Done
assignee: []
created_date: '2026-12-14T23:40:00Z'
updated_date: '2026-12-16T06:45:00Z'
labels:
  - security
  - nixos
  - review-2026-12
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by the 2026-12-14 multi-model review at a48e003 (GLM 5.3 P2-1, DeepSeek V4 Pro #1). nixos/nix-p2p.nix:524-647: the daemon (holds the LAN signing key credential, parses untrusted LAN/upstream input, spawns nix-store) has only DynamicUser/StateDirectory/LimitNOFILE/MemoryMax, while the sibling nix-p2p-upstream sets PrivateTmp, ProtectSystem=strict, ProtectHome, NoNewPrivileges, RestrictAddressFamilies. MemoryMax applies only with libp2p.enable.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Daemon unit gets NoNewPrivileges, ProtectHome, PrivateTmp, RestrictAddressFamilies, PrivateDevices, empty CapabilityBoundingSet, ProtectSystem=strict
- [x] #2 NixOS VM test (lan-share + nix-daemon socket + store dump) passes with them
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Landed at bc0fff6 (commit e137894). Unit hardened: NoNewPrivileges, ProtectSystem=strict, ProtectHome, PrivateTmp, PrivateDevices, CapabilityBoundingSet empty, RestrictAddressFamilies [AF_UNIX AF_INET AF_INET6 AF_NETLINK] (AF_NETLINK per supervisor decision: getifaddrs/if-watch behind mDNS + wildcard listens need rtnetlink; the upstream relay unit keeps its strict list since it never runs libp2p), MemoryMax unconditional. nixos/vm-test.nix asserts every directive in force via systemctl show.
<!-- SECTION:NOTES:END -->
