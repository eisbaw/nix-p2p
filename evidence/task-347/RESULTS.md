# TASK-347: the lan-share daemon's own floor ('none' arm) - findings so far

Status: In Progress. Cause of the reported 100-155 ms narinfo fetches NOT reproduced; no AC met.

## Instrumentation
`request_timing=debug` (daemon-core, debug, off unless named in RUST_LOG):
UPSTREAM-SEND (reused, stale_pooled, connect_ms, tls_ms, headers_ms), NARINFO-CACHE-MISS
(read/inner/install ms), NARINFO-SERVE (fetch/total ms), NAR-HEADERS. lan_overhead.py and the VM
tournament run with RUST_LOG=info,narinfo_race=debug,request_timing=debug. Before master df0db9c
init_tracing dropped every `target=debug` directive, so NARINFO-RACE lines cited from runs after
a289631 were never emitted.

## VM tournament quick-small-none (graphviz, 1 ms LAN, 46 ms / 9.3 MB/s upstream, 1 run)
| run | rev | direct cold/warm ms | none cold/warm ms | none % | consumer daemon CPU ms none c/w (direct c/w) | load before/after |
|---|---|---|---|---|---|---|
| before/ | 2545829 | 3941/2876 | 4052/3304 | 102/114 | 895/798 (50/119) | 10.3 at start, 20.5 / 10.9 |
| iter-fix1/ | 874b1d1 | 6021/3185 | 4037/8594 | 67/269 | 853/908 (183/311) | 12.2 / 22.4: INVALID (load) |

Per request, from the before/ journal (cold + warm of the none arm):
* narinfo upstream sends: 30, 18 reused, 12 fresh (connect_ms median 47 = 1 RTT); headers p50 52 ms.
* NAR upstream sends: 56, 55 reused; headers p50 53 ms (1 RTT).
* NARINFO-SERVE total = upstream time (p50 48.5 ms); disk cache read <= 1 ms, install <= 49 ms
  (one outlier; p50 0). In the timed realise every narinfo had holders=0 head_start=0.
* So on the Nix -> daemon -> upstream path the daemon adds ~0 per request; a fresh upstream
  connection costs 1 RTT, as for Nix direct.
* Robust difference: the consumer daemon burns 800-900 ms CPU per graphviz realise in the none arm
  vs 50-311 ms when idle (direct arm), cold and warm alike; not attributed (perf refused:
  perf_event_paranoid=2 on this host).

## lan-overhead (direct/control/[healthy]/unreachable only)
| run | rev | load start/end | narinfo p50 control / healthy / unreachable vs direct | verdict |
|---|---|---|---|---|
| 20261205T022843Z | c72c2f4 (tracing cap bug: no timing lines) | 9.5 / 10.0 | 68 / - / 61 vs 93 | ok |
| 20261205T023807Z | c40259a (timing on) | 9.6 / 9.9 | 65 / 74 / 63 vs 70 | ok |
| 20261205T032616Z | 874b1d1 | 11.2 / 8.0 | 84 / - / 62 vs 85 | ok |
testproxy answers `Connection: close`, so every daemon upstream send there is a fresh connection
(connect_ms 0 on the bridge): lan-overhead cannot show keep-alive effects at all.

## Change
LanAfterFetch::on_fetched no longer polls `lookup` (-> `nix path-info` every 100 ms for up to 2 s
per fetched NAR, 4 slots) while Nix is still substituting; it indexes only, and the store index's
background admission (which waits for a quiet store) admits. Before: 1 'LAN custom metadata
published' for 28 fetched NARs, i.e. the polling was mostly wasted subprocesses. Daemon CPU did not
measurably drop (853/908 ms, at load 22), so this was not the CPU sink.

## Also seen
* Background admission after each realise spends ~32 s failing all 28 paths ('nix-store --dump
  failed' / 'not held by the availability index'): the tournament deletes them (fresh_store). A
  test artefact, but it overlaps the next arm's setup.
* iter-fix1 cold: 10 narinfos had holders=1 head_start 20 ms -> 124-153 ms (canary/holdings race
  right after the daemon restart); not seen in before/.

## Gates (874b1d1 + rustfmt)
fmt ok; just lint 18/18; just test 1187 passed 0 failed; e2e libp2p-lan-custom-build 37/37,
libp2p-lan-custom-private-bootstrap 38/38 (load 13.7 -> 20.3).
