---
id: TASK-556
title: >-
  Avoid duplicate path-info during keyless LAN restart without weakening supply
  revalidation
status: In Progress
assignee: []
created_date: '2026-12-22T03:17:00Z'
labels: []
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Reconfirm v0.2.0 and current HEAD before fixing. TASK-554 VM measurements show ~2.4s to index readiness on a 182-path supplier. BoundedLanStore::revalidate_keyless looks up and checks every persisted alias before network service. restore_persisted_aliases repeats those lookups. Preserve signature, trust-policy, path, size, hash and exclusion checks, memory bounds, conservative unresolved classification and alias eviction safety.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Red test demonstrates a duplicate lookup during startup, green proves one bounded lookup for valid keyless aliases and rejection of stale or untrusted metadata
- [ ] #2 Compare keyless restart readiness, cold and warm downloads, CPU and upstream fallback with the baseline in GitLab NixOS VMs
<!-- AC:END -->
