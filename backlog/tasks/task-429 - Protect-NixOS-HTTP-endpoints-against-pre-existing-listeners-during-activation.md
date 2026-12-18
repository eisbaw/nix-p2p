---
id: TASK-429
title: Protect NixOS HTTP endpoints against pre-existing listeners during activation
status: In Progress
assignee: []
created_date: '2026-12-17T20:26:00Z'
updated_date: '2026-12-18T09:10:00Z'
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
- [x] #2 Prevent disclosure to the wrong process during live enable or failed socket activation, retain direct fallback and test recovery
- [x] #3 Re-confirm SEC-54 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [ ] #4 If confirmed, fix with a failing regression first. Test live changes and disable in disposable NixOS VM including flushRuleset. Preserve explicit stop, fallback, and port defaults.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 87c64c1 before fixing. GitLab 1364 VM job 23745 switched on the module with unprivileged listeners on both ports. The signed fallback completed but alice received /nix-cache-info on 8082.

GitLab pipeline 1367 passed all 114 scheduled jobs on 6f15fb7. VM job 24058 passed live enable with both ports occupied by alice, no request disclosure, direct signed fallback, cleanup, restart and explicit worker stop.

SEC-54 review at 767f9c1. Preserve former cache URLs through port changes and disable. Live port changes replace the guard and an automatic nftables ruleset flush on disable may expose clients still using the previous URL to an unprivileged listener.

Reconfirmed at HEAD b003e14 before fixing. Reload replaces both tables with only current ports. Disable removes the table on a full ruleset reload. MR !21 exercises both transitions.
<!-- SECTION:NOTES:END -->
