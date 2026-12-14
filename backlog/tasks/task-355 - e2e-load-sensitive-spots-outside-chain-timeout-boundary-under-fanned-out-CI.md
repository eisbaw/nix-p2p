---
id: TASK-355
title: 'e2e: load-sensitive spots outside chain-timeout-boundary under fanned-out CI'
status: To Do
assignee: []
created_date: '2026-12-05T22:42:00Z'
updated_date: '2026-12-06T21:13:00Z'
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

Timeout sweep (branch timeout-sweep): hang guards raised and named. Harness: HTTP_HANG_GUARD_S=60 (admin/oracle HTTP, raw socket reads, daemon reachability), PROBE_ATTEMPT_S=10 (one readiness attempt), READY_TIMEOUT_S 45->180, CLIENT_HANG_GUARD_S=900 (client container runs, background client wait), soak client 240->900, proxy-record/activity/short-NAR/fault-count waits 20-45 s->60-180 s, provider-kill wait 180->600, port-free wait 60->120. check-fixtures preflight bite subprocesses 20->300 s (item 1 done). substituter-errors: in-container commands 90->300 s, client container 120->1800 s, nix-daemon stop 10->60 s. lan-custom: exec 120->600 s, readiness/mDNS/bootstrap waits 30-45->180 s, stop wait 15->60 s, probe socket/urlopen 1->10 s. testproxy tests: log-visibility and request read guards 10->60 s, single-flight waits 5-15->60 s. CI: e2e 30->60 min, e2e-address-plan and discovery-latency 60->120 min.
Still open (deadlines that ARE the claim, not raised):
- crash-sigstop-stall: recovered within 32 s (4x pinned stalled-download-timeout 8 s). Fails at ~3x CPU oversubscription locally, old and new code alike. Load-robust alternative to decide: attribute the recovery to nix's stall timeout from its own stderr ('Timeout was reached' on the daemon URL) and keep the wall clock only as a hang guard.
- chain-timeout-invariant: median per-hop added latency < 50 ms (PER_HOP_LATENCY_BOUND_MS), and the non-multiplication ratio at a 300 ms delay.
- libp2p scenarios: fixed kad settle sleeps (LIBP2P_CONVERGE_S 12, NETNS 16, MDNS 22) instead of polling an observable convergence condition.
- lan-custom: sleep 15 s past a 12 s provider-record expiry; 65 s idle before the first custom lookup.
- libp2p-dead-holder/peer-kill: provider SIGKILL 0.6 s after the consumer engages.
- concurrency soak: 3 s start barrier for overlap.
- crash-kill-during-narinfo: 3000 ms narinfo latency is the kill window.
- substituter-errors client nix.conf connect-timeout = 1.
- testproxy unit tests: unreachable fault fails fast < 500 ms; single-flight 30 s completion oracles vs a ~64 s negative control; 300 ms settle checks.
- Rust workspace tests were not swept (see TASK-344 for the fabric-libp2p timing tests).

2026-12-06: the still-open deadline-is-the-claim items are filed as subtasks TASK-355.1-.9 (one per item). The announce readiness race is TASK-356; the Rust fabric-libp2p timing tests are TASK-344.
<!-- SECTION:NOTES:END -->
