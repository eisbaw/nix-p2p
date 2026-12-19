---
id: TASK-532
title: SEC-88 Preserve private LAN classification across metadata shortening
status: To Do
assignee: []
created_date: '2026-12-19T08:26:00Z'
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
- [ ] #1 Re-confirm on current HEAD with a failing regression before changing production code
- [ ] #2 Exercise a LAN-signed unusual prefix with upstream 404 and a follow-up fetch. Retain private routing or fail closed with no upstream NAR GET.
<!-- AC:END -->
