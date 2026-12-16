---
id: TASK-395
title: 'Narinfo race: same hash fetched twice concurrently'
status: Done
assignee: []
created_date: '2026-12-16T01:40:00Z'
labels:
  - performance
  - lan-share
dependencies: []
priority: high
---

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Fixed by the merge at 4cebea2 (5df8b33). The prefetcher fetched a hash whose foreground (Nix) fetch was in flight: cold mpv tournaments showed 274-306 upstream narinfo requests for 182 paths. The in-flight map is now shared both ways (foreground registers and publishes; prefetch reuses any in-flight fetch), giving exactly 182 upstream narinfos - parity with direct. Paired cold mpv none: 107% (master, load 6-17) -> 104% [103-105] (load 4-6), matching the prefetch-off (104%) and no-cache (103%) floors without giving up the cache or prefetch. Test a_prefetch_reuses_a_foreground_fetch_of_the_same_hash fails on the old code (2 fetches).
<!-- SECTION:FINAL_SUMMARY:END -->
