---
id: TASK-429
title: Protect NixOS HTTP endpoints against pre-existing listeners during activation
status: In Progress
assignee: []
created_date: '2026-12-17T20:26:00Z'
updated_date: '2026-12-18T07:30:00Z'
labels:
  - security
  - nixos
  - hardening
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
SEC-16 follow-up from review. The loopback reservation protects normal worker downtime. If an account already owns a port before initial activation or a socket unit fails, Nix may still have the URL configured. Re-confirm against current HEAD before fixing. Preserve direct fallback and do not disable nix-daemon.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Reproduce or disprove on current HEAD in a multi-user VM by claiming the configured port before enabling the module
- [ ] #2 Prevent disclosure to the wrong process during live enable or failed socket activation, retain direct fallback and test recovery
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 87c64c1 before fixing. GitLab 1364 VM job 23745 switched on the module with unprivileged listeners on both ports. The signed fallback completed but alice received /nix-cache-info on 8082.
<!-- SECTION:NOTES:END -->
