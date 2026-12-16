---
id: TASK-311
title: Peers decline NAR serves as Busy under ordinary Nix parallelism
status: To Do
assignee: []
created_date: 2026-10-07 05:17
updated_date: '2026-12-16T16:53:00Z'
labels:
  - performance
  - lan
  - serve-budget
dependencies:
  - TASK-310
references:
  - fabric-libp2p/src/nar.rs
  - daemon-core/src/profile_budget.rs
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Observed 2026-10-07 on the deployed lan-share swarm (two peers on a 10.200.200.x tunnel). A cold realise of php-with-extensions with Nix max-substitution-jobs=16: in one run all 39 peer-held paths were declined with `serve in-flight budget is full`; repeats gave 0/41 and 22/41 declined, and a go closure gave 6 of 8. Both peers did it. The Busy decline is shared by two gates in `ServeGate` admission: the TASK-299 upload-rate shaper (128 MiB/1 s for serving profiles) and the in-flight uncompressed-bytes ceiling. The declined_busy and refused_upload_rate counters are not observable on the deployed hosts because the units run without --status-listen. A closure of 121 paths and 248 MiB of NAR should not exhaust either budget, so a budget leak (for example a reservation not released when the consumer drops the stream, see TASK-308.7) is a candidate cause, not yet confirmed.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Identify which gate declines, with counters from the status/metrics surface on a reproduction (container multi-node, Nix with 16 substitution jobs).
- [ ] #2 Fix the cause (leak or mis-sized budget) so a 16-way Nix realise of a 100+ path closure is not declined by an idle provider; budgets still bound real overload.
- [ ] #3 A consumer that is declined tries another provider or upstream without a Nix-visible error (depends on TASK-310).
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Coordinate before starting: the master checkout has uncommitted edits (2026-10-07) to daemon-core/src/profile_budget.rs, daemon-core/src/upload_ledger.rs and fabric-libp2p/src/nar.rs, which overlap these budget gates and possibly TASK-308.7. `just live-overhead realise` reports declined_busy per run.

Candidate root cause filed as TASK-374 (InflightMeter charges not released on dropped streams, Kimi 3.1 review 2026-12-14).

2026-12-16: the InflightMeter leak theory (TASK-374) is RULED OUT - the meter is fetch-side, per-transfer, feeds no gate. Most plausible cause: the upload-rate shaper (128 MiB/1 s window) tripping on 248 MiB closures over the fast tunnel; the repeat variance (0/41, 22/41, 39/39 declined) matches a window-boundary trip. Next: TASK-311 AC#1 (expose declined_busy vs refused_upload_rate on the deployed hosts / a run with --status-listen) and consider making the shaper budget refill per-transfer rather than a tumbling window.

2026-12-16 REPRODUCTION WITH COUNTERS (5x lan-overhead sweep, low load, logs-349 lanov-*.log): the warm FULL arm intermittently realises at ~5x its typical cost - repeats [416,381,68] and [69,356,71] vs typical 68-71ms - while the counters show up=0/99 upstream fetches, zero declines (rc=0, 404=0), all 99 NARs peer-served. VERDICT: the upload-shaper DECLINE theory is NOT supported by this reproduction (a decline would surface as upstream fallback fetches or errors, and there are none); the hiccup is inside the peer-serve warm path with no upstream and no declines. Attribution pending - needs the TASK-313 boundary tracing (lookup/dial/regenerate/compress/transfer/verify) on a repro loop; the intermittent pattern (sometimes 2 of 3 repeats, sometimes none) suggests host/container fs or scheduling interference is also a live hypothesis. The gate fail-closed on it correctly (run 4 full warm 381/293 = 30% breach).
<!-- SECTION:NOTES:END -->
