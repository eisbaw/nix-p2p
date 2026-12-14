---
id: TASK-375
title: Harden the nix-p2p-daemon systemd unit like nix-p2p-upstream
status: To Do
assignee: []
created_date: '2026-12-14T23:40:00Z'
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
- [ ] #1 Daemon unit gets NoNewPrivileges, ProtectHome, PrivateTmp, RestrictAddressFamilies, PrivateDevices, empty CapabilityBoundingSet, ProtectSystem=strict
- [ ] #2 NixOS VM test (lan-share + nix-daemon socket + store dump) passes with them
<!-- AC:END -->
