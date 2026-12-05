---
id: TASK-352
title: No penalty over cache.nixos.org under host load
status: To Do
assignee: []
created_date: '2026-12-05T07:43:00Z'
labels:
  - performance
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Owner requirement 2026-12-05 (PRD 'What good looks like'): even under load, nix-p2p must not be slower than using cache.nixos.org directly. So far load was treated as noise and runs above load 12 were discarded; instead it is a test condition. (1) Make the comparison fair under load: run direct and nix-p2p INTERLEAVED (A B A B ..., same closure, fresh stores) under a controlled, bounded load generator (e.g. stress-ng --cpu N --io M with a timeout, started by the harness, recorded), in the VM tournament and in lan-overhead, with medians over the pairs. (2) Find and remove what costs wall time under load: the lan-share daemon spends 800-900 ms CPU per graphviz realise with no peer vs 50-311 ms in the direct arm (TASK-347 notes; perf was not allowed on the host, so sample per thread inside the VM guest or with tokio-console/tracing spans); background admission spends ~32 s after each realise; calibration probes; any polling. (3) Keep work off the request path under load (bounded concurrency, lower priority / nice for background work, no blocking subprocesses on the request path).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Harness: interleaved direct/nix-p2p pairs under a recorded, bounded load generator in the VM tournament and lan-overhead
- [ ] #2 Daemon CPU per realise with no peer within 2x of the direct arm's idle daemon, with the sinks named
- [ ] #3 Under load (e.g. 2x cores of CPU load): every arm (none, full, half, frozen) at 1 ms and 20 ms LAN no slower than direct beyond the paired noise
- [ ] #4 Gate in just lan-overhead includes a loaded variant
<!-- AC:END -->
