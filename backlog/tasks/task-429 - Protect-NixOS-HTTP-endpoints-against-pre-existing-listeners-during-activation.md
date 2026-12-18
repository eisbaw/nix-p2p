---
id: TASK-429
title: Protect NixOS HTTP endpoints against pre-existing listeners during activation
status: Done
assignee: []
created_date: '2026-12-17T20:26:00Z'
updated_date: '2026-12-18T11:24:00Z'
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
- [x] #4 If confirmed, fix with a failing regression first. Test live changes and disable in disposable NixOS VM including flushRuleset. Preserve explicit stop, fallback, and port defaults.
- [x] #5 Re-confirm socket migration on current HEAD before fixing. Live port changes must bind both new ports and release both old sockets, including inactive proxy services.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 87c64c1 before fixing. GitLab 1364 VM job 23745 switched on the module with unprivileged listeners on both ports. The signed fallback completed but alice received /nix-cache-info on 8082.

GitLab pipeline 1367 passed all 114 scheduled jobs on 6f15fb7. VM job 24058 passed live enable with both ports occupied by alice, no request disclosure, direct signed fallback, cleanup, restart and explicit worker stop.

SEC-54 review at 767f9c1. Preserve former cache URLs through port changes and disable. Live port changes replace the guard and an automatic nftables ruleset flush on disable may expose clients still using the previous URL to an unprivileged listener.

Reconfirmed at HEAD b003e14 before fixing. Reload replaces both tables with only current ports. Disable removes the table on a full ruleset reload. MR !21 exercises both transitions.

Reconfirmed at 0b36dbf before fixing. Job 27853 on negative control 86fef9d fails during the move to 8084 and 8085. Journal reports both socket units not functional until restarted. Current HEAD uses identical fixed socket and proxy names regardless of port. The pinned switch-to-configuration-ng explicitly skips a changed socket, and the proxy service definition itself does not change. Use distinct unit identities across ports and run the same VM with old and current guard behavior.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Job 27853 identified the inactive socket after a port change. The isolated pre-fix guard in 28217 exposed requests to unprivileged listeners on retired ports. Job 28214 passed idle and active migration, fallback, disable, nftables reload and stop with the retained guard.
<!-- SECTION:NOTES:END -->
