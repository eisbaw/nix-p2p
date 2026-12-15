---
id: TASK-394
title: 'NAR redirect: never proxy a NAR to sample the upstream bandwidth'
status: Done
assignee: []
created_date: '2026-12-15T23:13:00Z'
labels:
  - performance
  - lan-share
dependencies: []
priority: high
---

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed in 933bf94 (commit 46912db on the merged branch). The sampler claimed one large unheld NAR after each daemon restart and proxied it through the daemon to measure upstream bandwidth (nar_redirect.rs sample_this_nar) - exactly one such proxied 5.6 MB NAR appeared in every cold mpv tournament run, none in warm, matching the cold-only NAR-phase residual (104-105% of direct). The daemon now learns upstream bandwidth only from bodies it already carries; a stale/restored estimate keeps serving the peer-or-upstream rule until a real transfer renews it. Tests pin the new contract (sample_rule, a_cold_nar_is_never_proxied_to_measure_the_upstream) and fail on the old rule.
<!-- SECTION:FINAL_SUMMARY:END -->
