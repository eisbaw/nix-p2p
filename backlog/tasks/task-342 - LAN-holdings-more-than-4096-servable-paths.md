---
id: TASK-342
title: 'LAN holdings: more than 4096 servable paths'
status: Done
assignee: []
created_date: '2026-12-04T18:11:00Z'
updated_date: '2026-12-18T10:19:00Z'
labels:
  - lan-share
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
TASK-335 caps the servable holdings set at 4096 paths (64 KiB, sent once per connection) with no eviction once full, so a desktop store of ~150k paths is mostly invisible to peers. Measured costs (evidence/task-335/holdings-bench.txt): exact encoding 16 B/path, 2.4 MB at 150k; probe ~0.2-0.4 us; host store listing 132k entries in 199-333 ms. Raise the cap or replace it with a byte budget plus a policy for what to list (recency of use, closure of recent builds), and keep the delta exchange.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 A node with > 4096 servable paths lists all of them, or a documented subset chosen by a stated policy
- [x] #2 Wire and memory cost at 150k paths measured and recorded
- [x] #3 Tests for the limit/eviction behaviour
- [x] #4 Re-confirm PERF-16 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #5 If confirmed, fix with a failing regression first. Test configured limits beyond 1024 and 4096, preserve independent bounded remote storage, avoid repeated wasted admissions and document capacity behavior.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
PERF-16 review at 99f5d25. Align LAN publication capacity with the supported path budget. LAN metadata commits aliases up to 150000 but local provider records cap at 1024 and sequence counters at 4096. Repeated admission can reverify and persist paths that cannot publish.

Reconfirmed at HEAD 2dc3602 before fixing. GitLab 1353 job 22417. Local provider admission failed at 1025. Local values and sequence restart failed at 4097.

GitLab pipeline 1356 passed all 114 scheduled jobs on 2491e75, including cargo-test 22768. Local LAN workload of 4097, maximum budget configuration, independent remote budgets and eviction passed. A 150000-path resource measurement remains separate.

GitLab 1371 cargo-test job 24409 passed holdings_accept_150k_servable_paths_and_verify_wire_and_memory_costs at 2474725. The servable cap and verified least-recently-used eviction policy are documented in docs/lan-holdings.md. At 150000 paths the test checks encoded size and retained set payload in bytes. Exact public 2400026 and 2400000, all custom 3600026 and 3600000. Bloom public 375036 and 375008, all custom 1575036 and 1575008. These are payload bounds, excluding allocator and process overhead.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at 89fb0cf (merge of bf5a465). Raised LAN servable path cap from 4096 to MAX_LAN_SERVABLE_PATHS=150,000 (MAX_LAN_STATE_BYTES=64 MiB, MAX_HOLDINGS_BYTES_PER_PEER=4 MiB) with deterministic LRU eviction in AnswerCache and LanAliases (candidate verification runs before any eviction so corrupt candidates never evict healthy aliases). Measured at 150k paths: Exact store+nar=2.29 MiB wire/RAM (10.41ms build, 1.20ms apply, 255/405ns probe), Exact store+nar+custom=3.43 MiB, Bloom store+nar=366 KiB (0.84% FP), 1% churn delta=24 KiB; host /nix/store 138,544 entries in 206.1ms. Bite-proven by 5 new unit tests; docs/lan-holdings.md, docs/lan-custom-builds.md, nixos/nix-p2p.nix updated.
<!-- SECTION:FINAL_SUMMARY:END -->
