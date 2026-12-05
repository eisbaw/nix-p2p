---
id: TASK-352
title: No penalty over cache.nixos.org under host load
status: In Progress
assignee: []
created_date: '2026-12-05T07:43:00Z'
updated_date: '2026-12-05T08:05:00Z'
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
- [ ] #5 NAR requests the decision sends upstream are answered with a redirect to the upstream file; a VM test shows Nix follows it and falls back cleanly when it fails
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Design (owner, 2026-12-05): with holdings known in advance, 'no usable peer' / 'peer slower' is a local decision, so nix-p2p must cost ~nothing for the whole closure. Keep proxying NARINFOS through the daemon (a 200, so Nix never caches a nix-p2p 404 for an hour via narinfo-cache-negative-ttl, and the peer decision stays live), but for a NAR the decision sends upstream, answer the NAR request with an HTTP redirect (302) to the upstream file (cache.nixos.org base + the narinfo URL) instead of proxying the bytes: Nix then downloads from the CDN itself and the daemon does no TLS/copy work for those bytes. NARs a peer wins are served as now. Verify first in a VM test that Nix's file transfer follows the redirect for substituter files, and what Nix does when the redirected fetch fails (expected: falls back to its next substituter). Measure daemon CPU per realise and the none/half/frozen arms before and after.
<!-- SECTION:NOTES:END -->
