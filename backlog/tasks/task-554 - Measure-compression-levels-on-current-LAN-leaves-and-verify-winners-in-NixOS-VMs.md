---
id: TASK-554
title: >-
  Measure compression levels on current LAN leaves and verify winners in NixOS
  VMs
status: In Progress
assignee: []
created_date: '2026-12-22T00:31:00Z'
labels: []
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Reconfirm v0.2.0 and current HEAD. TASK-269 modeled whole NAR compression and TASK-270 targeted WAN negotiation. Benchmark the actual LAN /nar/4 independent leaf codecs and levels. GitLab only. Preserve wire compatibility, signature authority and resource bounds.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Red-first tests for sweep correctness and exact round trips including final short leaves
- [ ] #2 Compare raw, current LZ4 and zstd levels on identical real NARs with encode and decode CPU, wall time and byte counts in GitLab
- [ ] #3 Validate candidates against v0.2.0 using equivalent cold, warm and restarted NixOS VM runs with CPU, fallback and time results
<!-- AC:END -->
