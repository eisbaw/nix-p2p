# TASK-43 slow-hit cost capture - how to read it (honest notes)

`slow-hit-cost.json` is the LAST scenario run's raw capture (run 3, 2026-12-14).
Two of its fields are POLLUTED BY THE HARNESS, not daemon costs, and must not be
read as a measured slow-hit cost:

* `fault_on_s: 120.02` / `added_s: 118.38` - the cell-1 WALL time includes the
  injection trigger's own 120 s deadline wait (`_stall_provider_mid_body` never
  fired: `fired=False`). The CLIENT BUILD itself completed in ~2 s via the
  upstream fold. Run 2 showed the same shape with the then-600 s deadline
  (625.6 s scenario total).
* `upstream_nar_refetch_count: 0` - the daemon's own disk CACHE served cell 1
  (cell 0 had gone to upstream and cached `big`), so the proxy counted no
  second upstream NAR fetch. The `upstream_egress_bytes_fault_cell` value
  (115,344,397 B) is therefore cell 0's egress plus narinfos, not the fault
  cell's refetch.

`consumer_daemon_peak_rss_kb` (23,060 KiB) is a genuine fail-closed VmHWM read
of the consumer daemon (host-side /proc, monotone across both cells), and
`nar_size_bytes` is the signed payload size.

## What has and has NOT been proven

* PROVEN every run: the WEAK invariant holds end-to-end - the build completes
  (exit 0), the store path is byte-identical to the signed upstream (never a
  wrong byte), the store verifies clean, no orphan residue, and the
  verify-path corrupt control goes RED (the byte oracle bites).
* NOT yet observed green: the mid-body stall itself (a `fired=True` freeze
  landing between pass-2's start and its end, reddening then recovering with a
  NEW `stalled: no bytes for` marker and a real upstream fold within the pinned
  60 s added bound). Runs 2 and 3 both had `fired=False`, so the MECHANISM,
  fold and BOUND checks were RED by cascade in those runs.
* Root cause candidates for `fired=False` (harness-timing + HEAD state):
  (a) the 110 MiB body streams over loopback faster than the 20 ms /proc poll
  + 0.1 s grace, so the freeze lands after the body finished; (b) at HEAD the
  store-supply peer serve of `big` fails per-offer BEFORE pass-1 - the SAME
  signature that reddens the PRE-EXISTING `libp2p-peer-kill-mid-nar` positive
  oracle at HEAD (upstream.nar=1 there too; diagnostic run
  logs-43-diag-peerkill.txt, 16/18) - so no dump subprocess ever exists to key
  the freeze on. Until (b) is resolved the slow-hit cell cannot prove its peer
  path load-bearing on this host, exactly like its parent scenario.

## The pinned bound

`SLOW_HIT_ADDED_BOUND_S = 60.0` is a HANG guard, not a perf claim: ~4x the
expected fault cost (10 s shipped body-idle cut + one 110 MiB upstream refetch),
still below the neutralised-guard cost (coarse 60 s total deadline + refetch),
so a one-off mutation enlarging `SafetyEnvelope.body_idle_timeout`
(peer-fabric/src/budget.rs) should redden the bound assert.
