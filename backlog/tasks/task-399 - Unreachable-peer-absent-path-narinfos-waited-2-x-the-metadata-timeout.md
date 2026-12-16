---
id: TASK-399
title: 'Unreachable peer: absent-path narinfos waited 2 x the metadata timeout'
status: Done
assignee: []
created_date: '2026-12-16T08:56:00Z'
updated_date: '2026-12-16T09:18:00Z'
labels:
  - performance
  - lan-share
  - never-slower
dependencies: []
priority: high
---

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Refined at f55114e (commit 76ec1ea): the first cut used per-request SUSPECT (20 ms), which broke the healthy arm's canary (a busy peer answering its on-demand admission late is suspect but alive; the loaded grid failed healthy@0). The cut now uses ping-liveness (down/overdue, ~1.1 s) - provably not answering at all - via SwarmHandle::peer_not_answering. Verified both arms: unreachable c16 p50 461 ms / 0 over 1 s / stall not reproduced (was 20 002 ms), healthy c16 p50 2 ms with the peer serving 51/99; e2e libp2p-lan-custom-build 37/37 and private-bootstrap 38/38 pass (the flow the suspect-cut broke). Gates: 90 suites 1277 passed.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Fixed at 029c570 (commit 10350f4). The loaded-variant gate work (TASK-352 AC#4) caught it on first use: the lan-overhead lab's TASK-309 oracle reported 16/16 c16 narinfo probes at 20 000 ms (race 10 s + lagged retry 10 s re-asking the same now-suspect peer; an alive content-free router kept the race waiting too). ask_peers now yields nothing at once for a peer that has turned suspect or down, and the lagged retry only re-asks peers still answering. After: c16 p50 54 ms, 0/16 over 1 s, stall verdict gone (unloaded diagnostic run).
<!-- SECTION:FINAL_SUMMARY:END -->
