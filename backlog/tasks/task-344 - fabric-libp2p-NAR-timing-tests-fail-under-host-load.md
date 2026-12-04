---
id: TASK-344
title: fabric-libp2p NAR timing tests fail under host load
status: Done
assignee: []
created_date: '2026-12-04T18:12:00Z'
updated_date: '2026-12-04T20:52:00Z'
labels:
  - tests
  - flaky
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Observed during TASK-335 at host load 20-28: fabric-libp2p nar::tests::clean_fin_wins_simultaneous_request_half_close_and_records_success and nar::tests::process_mid_body_transport_failure_unwinds_before_the_serve_deadline fail even when run alone; daemon-libp2p --test multi_relay_hints (production_signed_hint_resolves_unknown_r2_and_is_load_bearing) and proc-supervisor --lib also failed in that run. They pass at load 4-13. Make them deterministic (paused tokio time, event-driven waits) without weakening what they assert.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 The listed tests pass with the host loaded (e.g. stress-ng or a parallel cargo build) in 10 consecutive runs
- [x] #2 No assertion weakened; each fix explains the race it removes
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Races found and fixed (one commit each, race explained in the message):
- multi_relay_hints production_signed_hint_resolves_unknown_r2_and_is_load_bearing (3b04ebf): test-topology race, not a product bug. Failing runs logged route=Direct for the empty-hint arm: C had a loopback listener, so P (circuit-only listener but free to dial out) reached C directly via DCUtR once the test opened the ambient R2 circuit; the product rightly prefers a live direct connection. Consumers now start without a listener (asserted).
- nar clean_fin_wins_simultaneous_request_half_close_and_records_success + process_mid_body_transport_failure_unwinds_before_the_serve_deadline (756ba02): 2 s serve deadline vs two `sh` passes + Bao hashing (1.5 s at load 30+; mid-body measured 1.507 s against its 1 s bound). The helper's deadline (600 s) is now out of reach of its bounded 30 s wait, so a serve that ends ended on its own outcome; an encoder left open until the deadline still fails the wait.
- Additional NAR timing tests that failed under the same load, outside the original list: absolute_deadline_reaps_a_backpressured_pass2_and_releases_its_reservation (afcfec6; the 500 ms deadline fired before pass 2 reached backpressure; the bound is now serve_limit <= elapsed < serve_limit + pass_delay, which still catches a deadline re-armed per phase), inflight_hwm_is_bounded_and_size_independent_under_a_slow_reader (9a34a9d; a 50 us sleep reader vs a CPU-starved Bao verifier thread; the reader now waits for a parked producer; mutating FETCH_OUT_CHANNEL_DEPTH to 1024 still fails), swarm real_two_node_process_serve_exposes_first_authenticated_leaf_before_later_eof (a5d8b84; the ready marker is written after the leaf, so sampling it raced).

PRODUCT BUG (proc-supervisor, fixed in 4e5f06b at the supervisor's request; merge review please look at it): streaming_process_distinguishes_exact_from_exact_plus_one exposed 8192..61440 of 65536 bytes under load. When the read that crosses stdout_limit also carried allowed bytes, supervise_owned_process_group queued them as pending_stdout and then called control.cancel(); the external-cancel path at the top of the next iteration dropped that pending chunk. stdout_exceeded_limit / stdout_bytes_read were always correct, so the NAR serve still failed an overrunning pass: no serve-path correctness impact. Fix: an overrun is no longer a cancel; it closes stdout and kills the group at once (kill condition also fires on stdout_exceeded_limit) and delivers the allowed prefix like a chunk before EOF; an external cancel still drops pending output. Regression tests: streaming_process_delivers_the_allowed_part_of_the_crossing_read (an atomic sub-PIPE_BUF crossing write; fails 20/20 on the old code) and cancellation_drops_a_pending_overrun_prefix_for_a_non_draining_receiver (removing the cancel-path discard times it out).

Evidence: 10 consecutive runs of fabric-libp2p --lib, daemon-libp2p --test multi_relay_hints and proc-supervisor --lib under stress-ng --cpu 56 --fork 8 --hdd 2 (load 31-74), all green. Plus 60/60 proc-supervisor --lib runs (4 in parallel, stress-ng with cpu/fork/hdd/vm, load ~56), where the old code failed 5/60. fmt and clippy -D warnings pass. cargo test --locked --workspace --no-fail-fast: run 1 had 7 failures in untouched libp2p integration tests (nar_transport, nat_traversal, node_locator_discovery: EADDRINUSE on port-reuse dials, kad quorum/routing misses), which pass alone 3/3; run 2 passed in full (1163 passed, 0 failed). just lint: everything passes except check-source-guard, which already fails on master (NIX_P2P_ in daemon-libp2p/src/lan_metadata.rs, a file this task does not touch).

Infra note: this worktree and TASK-341 share CARGO_TARGET_DIR, and cargo's metadata hash for path packages ignores the worktree path, so concurrent builds mix sources (clippy failed against TASK-341's peer-fabric). `cargo clean -p` on the 5 packages removed 104 GiB of shared cache; the final gates used a private ~/.cache/nix-p2p-target-task344.
<!-- SECTION:NOTES:END -->
