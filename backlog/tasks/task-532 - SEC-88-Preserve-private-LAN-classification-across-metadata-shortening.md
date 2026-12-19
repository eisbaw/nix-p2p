---
id: TASK-532
title: SEC-88 Preserve private LAN classification across metadata shortening
status: Done
assignee: []
created_date: '2026-12-19T08:26:00Z'
updated_date: '2026-12-19T13:58:00Z'
labels:
  - security
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 4876d120 and GitLab master 9b73ec08. Re-confirm against current HEAD before fixing. If stale, record evidence and close. Conditional privacy risk requiring atypical signed store prefixes. daemon-libp2p/src/lan_metadata.rs validate_lan_metadata shortens the unsigned URL before lan_only_metadata repeats verification. A 1200-byte store prefix, 32 references and a 5000-byte original URL can cross the fingerprint budget on rewrite. When the path exceeds the correlation cap, daemon-core/src/server.rs may allow an unscoped digest token upstream. No standard /nix/store bypass observed. Related TASK-411, 431, 492.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD with a failing regression before changing production code
- [x] #2 Exercise a LAN-signed unusual prefix with upstream 404 and a follow-up fetch. Retain private routing or fail closed with no upstream NAR GET.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed on the source tree merged at 5be0af67. Red job 37245 returned an unclassified custom URL after an upstream 404. The tighter pre/post rewrite fingerprint budget now refuses that answer before a follow-up NAR URL can be issued. GitLab job 37336 passed at ad298ad9 in !55.
<!-- SECTION:NOTES:END -->
