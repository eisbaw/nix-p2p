---
id: TASK-393
title: 'NixOS module: do not add cache.nixos.org twice as a substituter'
status: To Do
assignee: []
created_date: '2026-12-15T13:53:00Z'
labels:
  - performance
  - nixos
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
From the 2026-12-15 model panel (Kimi K3.1 Pro, Gemini Carbon, GPT 6.2 Astra) on never-slower (Carbon #5). nixos/nix-p2p.nix merges [daemon?priority=10 upstream?priority=50] with the NixOS default cache.nixos.org (priority 40): with upstream = cache.nixos.org Nix gets three substituters (two the same cache): an extra nix-cache-info fetch and a duplicate fallback on every miss. The tournament forces two (lib.mkForce), so it does not see this.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Generated nix.conf lists the upstream once (daemon + one upstream)
- [ ] #2 Assertion/test on the module output
<!-- AC:END -->
