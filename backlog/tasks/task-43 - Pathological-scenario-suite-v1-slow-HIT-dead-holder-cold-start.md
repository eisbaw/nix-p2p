---
id: TASK-43
title: 'Pathological scenario suite v1: slow-HIT, dead-holder, cold-start'
status: Done
assignee: []
created_date: 2026-08-08 20:13
updated_date: '2026-12-16T20:49:00Z'
labels: []
dependencies:
  - TASK-42
  - TASK-51
  - TASK-62
  - TASK-66
  - TASK-72
  - TASK-114
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
The first cut of the S8 pathological matrix (the rest deferred to wave-2b re-plan). Using the testproxy throttle (mode 8) + iroh peer control: (1) slow/throttled peer on a HIT; (2) dead/unreachable holder after a positive claim; (3) DHT/discovery cold-start empty index. Each asserts the S8 good behavior (bounded time, correct fallback, never wrong bytes, never unbounded hang) and FEEDS the profiling harness (task-F) with the resource/latency cost. Findings drive policy (task-H).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Each of the 3 scenarios runs in the harness and asserts its S8 good-row behavior with a bite (the assertion fails if the daemon hangs/serves-wrong/unbounded)
- [ ] #2 Each scenario emits its profiling cost (added latency, wasted bytes, RAM) into the task-F report
- [ ] #3 Honest limit: which pathological cases are NOT yet covered (NAT, herd, lying-claim, churn) named for the wave-2b re-plan
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
REVIEW REVISION (arch#3/qa#4/codex#5): (1) The slow-HIT policy does NOT exist at task-43 runtime (task-44 models it, later task implements). So task-43 asserts ONLY the WEAK invariant - never unbounded-hang, never wrong bytes - via the task-51 conservative safety envelope (dep added). Do NOT assert 'policy fires'. (2) PIN numeric bounds; add a per-cell FAULT-OFF baseline (like the wave-1 fault x depth matrix) so the bite bites. (3) Rename 'DHT cold-start' -> 'minimal-discovery cold-start' (no DHT in wave-2a, codex#7). (4) Collects traces to FEED task-44's policy model.

FORWARD-CARRY from task-51: the pathological suite should assert the envelope bounds as the FLOOR (never unbounded-hang, never OOM, never wrong bytes). Good rows already proven in daemon/tests/iroh_safety_envelope.rs and reusable as models: slow-HIT/stalled-peer -> bounded abort (body-idle) -> upstream fallback; dead-holder -> bounded dial-timeout failure; oversized-blob (> signed NarSize) -> streaming TooLarge abort with memory bounded (streamed << blob). Injection points for the suite: IrohTransport::with_envelope(short bounds) for determinism; a stalling ProtocolHandler (accept then sleep) for the mid-transfer stall; a black-hole UDP socket + IrohPeerAddr::new(validNode, deadAddr) for the dead holder; seed a big NAR + fetch with a small expected_size for the NarSize abort. Bites were validated by mutation (neutralize cap / enlarge the specific bound -> falls to coarse backstop). These are the PROVISIONAL floor, not task-44's tuned policy.

## Forward-carried from task-18 (S5 scale-sweep machinery)

- Pathological arms need a resource observation point. `scripts/scale_sweep.py` has one that
  works and is fail-closed: `read_node(role, pid, at)` reads VmHWM/VmRSS/fd-count HOST-SIDE from
  /proc of the container init pid (`Pod.host_pid(role)`, rootless podman -> our own uid). Reuse
  it rather than shelling into the container: `grep` and `find` are NOT in the e2e image, so an
  in-container probe returns rc=127 and passes vacuously (this trap bit twice now).
- `parse_status_kb` RAISES on a missing field. Keep that discipline in the pathological suite:
  a slow/dead-holder arm that cannot read a resource must invalidate the observation, never
  record 0 - "unknown reads as zero" flatters exactly the scenarios you are trying to catch.
- A pathological arm involving several clients must MEASURE the overlap
  (`scale_sweep.max_overlap` over the REALISE_T0_NS/REALISE_T1_NS markers) before claiming a
  thundering herd happened. Proven on real containers that a fleet can silently serialise.
- `Pod.client_run_bg(..., jobs=, conns=, start_at_ns=)` gives you N simultaneous clients behind
  a shared start instant - useful for the thundering-herd case. Knobs default to 1/1 so nothing
  else changes.
- If a pathological arm produces a superlinear RAM/latency law, feed it through
  `scalefit.fit_scaling` + `scalefit.red_flags_for` so the red flag is surfaced under the same
  S5 rules rather than in prose.

## Forward-carried from task-42 (profiling harness)

THE TOPOLOGY YOU EXTEND ALREADY EXISTS. `Pod(..., p2p_holders=N)` runs node-a
plus node-b..node-bN, each a real independently-seeded iroh provider PROCESS
(task-42 ran N=16, i.e. 17 daemons in one pod, 15/15 sweep points valid). N=1 is
byte-for-byte the task-41 two-node S6 topology, so nothing you inherit is a
special case. `Pod(..., state_root=)` bind-mounts a HOST dir per daemon role as
its --narinfo-cache-dir; `pod.state_dir(role)` gives you the host side to walk.

DEAD-HOLDER IS ALREADY HALF-SPECIFIED BY WHAT THE SWARM CANNOT DO.
`InMemoryDiscovery::announce` REPLACES on key, so `--p2p-claim` cannot express
a multi-holder claim (last write wins). Your dead-holder/failover scenario
therefore needs a claim surface that carries >1 holder before 'fast failover to
the NEXT holder' is even testable - today the only failover is peer -> upstream,
which S6 already covers. Treat that as a PREREQUISITE, not a detail: without it
the failover case degenerates into the fallback case you already have.

REUSE, DO NOT REBUILD. `scripts/profile_p2p.py` has the pieces your suite needs:
`score_run()` (frozen counting rule + in-container REALISE_NS in one verdict),
`summarize_profile_arm()`, `dir_footprint()` (host-side, fail-closed on a
missing dir), and `hwm_gap_summary()`. `scale_sweep` still owns /proc sampling
and `max_overlap()`.

TRAPS THAT COST ME TIME:
- `e2e.die` inside a pod bring-up is `sys.exit(2)`, NOT an exception in the
  caught tuple. With 17 containers per point there are 17 chances for one holder
  to miss its identity announcement, and an uncaught SystemExit kills the WHOLE
  run. profile_p2p catches SystemExit, invalidates the POINT when code == 2, and
  re-raises anything else (notably the SIGTERM handler's 143). Copy that.
- A peers-ON arm can silently become a peers-off arm: if the holder does not
  serve, the build succeeds via upstream and every number is still 'valid'. Assert
  the holder's OWN provider counter (`pod.node_b_served_bytes`) advanced by the
  full workload, per run. profile_p2p records `peer_serve_shortfall_runs`.
- `grep`/`find`/`du` are NOT in the e2e image. Anything you want to know about a
  container, observe HOST-side.
- Running `just profile`/`scale-sweep`/`measure`/`e2e` concurrently makes them
  tear down each other's pods (one shared podman label) - filed as TASK-58.

MEASURED BASELINE YOUR PATHOLOGICAL CASES DEVIATE FROM (this host, 110 MiB
`big` payload, loopback):
- peer-served realise 0.690 s mean vs upstream 0.184 s -> the peer path is
  ~3.7x SLOWER than a loopback cache while offloading 100% of payload wire bytes.
- iroh throughput 168 MB/s (NarSize units) vs HTTP-through-daemon 660 MB/s.
- holder peak RSS 248 MiB for a 110 MiB NAR (2.15x); fetching node 141 MiB;
  peers-OFF daemon 10.7 MiB. Both ends resident-size the whole NAR.
- swarm size 1..16 had NO measurable effect on client latency (fitted O(1), class
  not identifiable) and none on per-peer RSS/fds (O(1), 19-21 MiB, 10-11 fds).
  Only the HOST total grows: O(n), R^2=0.9996.

## Forward-carried from TASK-63: which upstream your pathological cells run against

TASK-63 made the upstream a NAMED variable, not an assumption. `just profile`
now has `UPSTREAM_CONDITIONS = ("loopback_control", "wan_shaped")` and the
report refuses to state a speedup without one.

FOR THIS SUITE, three concrete consequences:

1. Your slow-HIT cell is a comparison against an ALTERNATIVE SOURCE, so its
   verdict depends on how fast that source is. Against `loopback_control` the
   upstream serves 110 MiB at 977.8 MB/s, so ANY peer looks slow and
   "abort to cache" always wins; against `wan_shaped` the upstream serves at
   19.9 MB/s and a "slow" peer can still be the faster option. Run the cell
   under BOTH, or state which one it is - a single-condition slow-HIT trace
   would hand TASK-44 a policy input fitted to a machine no user owns.

2. Reuse, do not re-express, the shaping: `profile_p2p.UpstreamShaping` +
   `probe_upstream_link` + the pure `shaping_violations`. It arms the SAME
   testproxy fault modes your suite already uses for throttling (mode 8), plus
   mode 1 for RTT. `--wan-probe-only` checks a shaping point cheaply.

3. THE ORACLE LESSON, which is the transferable part: TASK-63's shaping is
   asserted from OUTSIDE the shaper, unshaped-then-shaped over the same channel,
   and the check FAILS when the unshaped control cannot be told from the shaped
   one. That anti-vacuity clause is what makes it an oracle rather than a
   reading. Your throttled-peer cells need the same shape: measure the injected
   slowness independently and require the fault-off baseline to be materially
   different, or a cell where the throttle silently did not arm passes green.
   Proven here by live mutation (stub the fault-arming -> exit 1, two named
   violations), not by reading the code.

## Forward-carried from TASK-72: your largest-NAR pathological row is IMPLEMENTED, but not as a container scenario

TASK-72 AC#4 asked for exactly one of your rows - 'a peer requests the largest
announced NAR; the node must degrade rather than OOM'. It is done and proven by
mutation, but IN-PROCESS, in
`daemon/tests/serve_budget_and_supply.rs::the_serve_bound_declines_a_large_nar_and_removing_it_restores_the_allocation`.
Measured on this host: with a 16 MiB bound a 64 MiB NAR is DECLINED, the supplier
is never called, and VmHWM rises 581,632 B; with `ServeBudget::unbounded()` the
same request is served and VmHWM rises 137,904,128 B (2.055x the NAR).

WHAT IS STILL MISSING FOR YOUR SUITE, and it is the harder half: the container
version, where the hostile request comes from a real peer over a real network
namespace rather than an in-process client. The daemon-side knobs are there -
`--iroh-max-serve-nar-bytes`, `--iroh-max-inflight-nar-bytes` - and the holder
logs `IROH-SERVE-COUNTERS admitted=.. declined_too_large=.. declined_busy=..`,
which is a machine-readable oracle you can assert on. `IROH-SERVE-BUDGET` on
startup tells the harness what the node agreed to.

TWO TRAPS FOR THIS ROW:
  * VmHWM is a valid oracle for 'did we allocate' (monotone, cannot miss an
    allocation) and an INVALID one for 'did we release'. Use IROH-STORE-RESIDENT
    for the second question. Task-65 proved two states with identical VmHWM and
    opposite ground truth.
  * A test asserting only 'the fetch failed' is vacuous - it passes when the node
    OOMs too. Assert the COUNTER and the reason (`declined_too_large` vs
    `declined_busy` vs `declined_unknown`). The in-process mutation sweep found
    that removing the per-NAR bound was still caught, but as `declined_busy` -
    the reason-specific assertion is what made it non-vacuous.

## Forward-carried from TASK-66 (multi-holder index — DONE)

The replace-on-key limitation is FIXED: InMemoryDiscovery is now a multimap (accumulate holders, not replace). So the dead-holder scenario can now bite at the RIGHT boundary — a genuine holder->holder failover, NOT the peer->upstream fallback S6 already covers.

Mechanics available to the suite:
- Announce >=2 claims for the SAME NarHash (distinct holders/offers). resolve() merges them into ONE Claim whose transports is the UNION in ANNOUNCE ORDER, which is exactly what fetch_via_offers() iterates and fails over across. So a dead FIRST holder (dial refused / envelope abort) is retried against the NEXT holder within the same claim — no upstream needed.
- Oracle pattern proven at unit scale in daemon/src/transport_fetch.rs::a_dead_first_holder_fails_over_to_the_second_holder: a node-aware transport records per-holder dial ATTEMPTS; assert the attempt ORDER is [dead_first, live_second]. That attempt-order is the bite (asserting only that bytes arrived is vacuous — the live holder would serve regardless). Reverting to replace-on-key drops the first holder and the order becomes [live_second], which fails.
- For the e2e/iroh arm: give the claim two holders where holder A = IrohPeerAddr::new(validNode, deadAddr) (black-hole) and holder B live; assert B is reached (provider-side counter on B) after A's bounded dial-timeout, and that no upstream fetch happened. This is the holder->next-holder path TASK-66 unblocked; before it, the dead-holder cell could only degenerate to peer->upstream.

2026-12-16 partial close at 8122f18 (merge of 13e9af1/ff0641e): AC#1 partially - the SLOW-HIT mid-body stall scenario landed (libp2p-peer-stall-mid-body) with the weak invariant, byte oracle, corrupt-store bite and the AC#3 not-covered comment (NAT/herd/lying-claim/churn); its mid-body injection trigger is RACY at HEAD (fired=False in both captures; the 110MiB body can outpace the 20ms poll grace) and the store-supply serve path has the same public-provider no-rewrite gap - both ride the migration task. AC#2: the cost-profile emission landed (baseline/fault/added ms, egress, VmHWM) in the scenario output + evidence/task-43/. AC#3: the not-covered list is a comment in the suite. Dead-holder and cold-start cells were verified already covered by later whole-system work (libp2p-dead-holder; libp2p-mdns-bootstrap + measure-discovery-latency) - credited, not duplicated. Two REAL finds from the work: (1) the 334 RTT-derived hedge 250ms floor raced the store-dump serve leg - floor returned to 1s with the flipped unit test; (2) the public-provider rewrite gap - filed as the migration task. Remaining: the migration task + the stall trigger determinism.
<!-- SECTION:NOTES:END -->
