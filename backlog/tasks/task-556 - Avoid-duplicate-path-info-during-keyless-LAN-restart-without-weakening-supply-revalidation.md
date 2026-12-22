---
id: TASK-556
title: >-
  Avoid duplicate path-info during keyless LAN restart without weakening supply
  revalidation
status: Done
assignee: []
created_date: '2026-12-22T03:17:00Z'
updated_date: '2026-12-22T06:32:00Z'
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
- [x] #1 Red test demonstrates a duplicate lookup during startup, green proves one bounded lookup for valid keyless aliases and rejection of stale or untrusted metadata
- [x] #2 Compare keyless restart readiness, cold and warm downloads, CPU and upstream fallback with the baseline in GitLab NixOS VMs
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Red 46027 found two lookups per path for all 182 paths. At f4725ebd the unchanged retry 46604 ran v0.2.0 then the candidate in the same GitLab job. Five guest monotonic process-start to index-ready medians: 1482137 us vs 874523 us (-41%). All five histograms per build show exactly 182 paths queried twice vs once. Post-restart cold/warm transfer medians in ms: 14861/12918 vs 15031/12678. Supplier CPU ms: 17572/15687 vs 16492/16166. Consumer CPU ms: 13740/13253 vs 13506/13215. Median upstream requests 1 per case. Origin bytes 359483/470377 vs 3122061/1759026. Before restart full cold/warm 14556/12450 vs 14267/12051. The speedup is startup only. Variable runner load matters: 46328 was slow, and release control 46595 failed to offload a majority under load. Job 46501 covered authority, binding, single-use and bounds. Recovery uses the existing query for overflow.
<!-- SECTION:NOTES:END -->
