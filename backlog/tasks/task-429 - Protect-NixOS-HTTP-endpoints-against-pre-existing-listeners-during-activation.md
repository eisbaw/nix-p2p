---
id: TASK-429
title: Protect NixOS HTTP endpoints against pre-existing listeners during activation
status: To Do
assignee: []
created_date: '2026-12-17T20:26:00Z'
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
- [ ] #1 Reproduce or disprove on current HEAD in a multi-user VM by claiming the configured port before enabling the module
- [ ] #2 Prevent disclosure to the wrong process during live enable or failed socket activation, retain direct fallback and test recovery
<!-- AC:END -->
