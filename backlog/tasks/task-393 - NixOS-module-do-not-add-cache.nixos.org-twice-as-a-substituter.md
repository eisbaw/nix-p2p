---
id: TASK-393
title: 'NixOS module: do not add cache.nixos.org twice as a substituter'
status: Done
assignee: []
created_date: '2026-12-15T13:53:00Z'
updated_date: '2026-12-16T09:45:00Z'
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

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at 4d92635 (commit cbd217b + ruff format). When cfg.upstream is cache.nixos.org the module adds only the daemon substituter (NixOS's own default is the fallback at priority 40; daemon stays first at 10): substituters go from 3 entries naming the cache twice to 2. Other upstreams keep the explicit fallback. Eval gate scripts/check-nixos-substituters.py with --self-test, wired into both CI matrices; ruff clean.
<!-- SECTION:FINAL_SUMMARY:END -->
