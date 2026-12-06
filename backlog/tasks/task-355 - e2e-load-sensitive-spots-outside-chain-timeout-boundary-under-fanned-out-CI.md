---
id: TASK-355
title: 'e2e: load-sensitive spots outside chain-timeout-boundary under fanned-out CI'
status: To Do
assignee: []
created_date: '2026-12-05T22:42:00Z'
updated_date: '2026-12-05T23:51:00Z'
labels: []
dependencies: []
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found while fixing chain-timeout-boundary's margins, under heavy local contention (8 concurrent copies + CPU hog, load 30-50 on 14 threads):
1. check-fixtures preflight self-test bites run subprocesses with timeout=20 (scripts/check-fixtures.py, the post-commit output poison bite and the reclaim.sh bite); reclaim.sh exceeded 20 s and the harness refused to run (FATAL check-fixtures gate failed). Every e2e job runs this preflight.
2. podman under many concurrent runs: 'pod create ... database is locked' (exit 125/126) aborts a run; CI job 7450 hit a 126 FATAL too.
3. chain-timeout-invariant asserts a median per-hop added latency < 50 ms (PER_HOP_LATENCY_BOUND_MS) and a non-multiplication ratio with a 300 ms delay: upper-bound timing checks that host load can push over. Passed in pipeline 1156; not observed failing yet.
Decide per item: wider/derived bounds, retry on podman lock, or accept and document.
<!-- SECTION:DESCRIPTION:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Item 2 addressed in the same branch: the harness's run() now retries a podman command refused with 'database is locked' (bounded, logged), Pod.stop reports a failed pod rm, and a pod waits for its host ports to be free before publishing them (dies naming the holders). Items 1 and 3 remain.
<!-- SECTION:NOTES:END -->
