---
id: TASK-515
title: PERF-52 Prevent stale metadata timers from suppressing responsive LAN peers
status: Done
assignee: []
created_date: '2026-12-18T14:47:00Z'
updated_date: '2026-12-18T18:03:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
TASK-335 introduced RTT detection. An old stalled stream can override a newer successful metadata response. Warm Nix installs reuse transport choices from cold metadata.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Re-confirm on current HEAD before fixing
- [x] #2 Test overlapping metadata responses and late timers, preserve frozen single-request detection and compare warm VM source counts and time
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at bcf3428. Each stale RTT timer independently marks a responsive peer suspect. Job 29144 shows 13 peer transfers persisted across three warm runs, but does not establish a causal effect of the timers.

Red at 2151ba9 in GitLab workspace tests 29712. The stale timeout suppressed the responding peer while the frozen-peer control passed.

GitLab 29747 at 7812125 passed overlapping timers, fresh freeze and peer replacement controls. Paired VM job 29830 measures the combined effect.

Paired VM job 29830. Full warm slowed from 14869 to 22943 ms, with 18 raw peer serves and 164 origin NARs. The handoff reduction is verified but does not establish an install speedup. Re-test with PERF-53 and PERF-54.

GitLab 1419 passed 121 jobs at 5842914. Paired job 30195 full warm medians 14223 ms vs 18307 before and 22897 direct. Median run 121 raw serves, zero zstd, 61 origin. Cold full 25787 vs 23651 direct. Combined results vary and do not isolate this change.
<!-- SECTION:NOTES:END -->
