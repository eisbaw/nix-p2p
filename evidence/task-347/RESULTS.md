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

## 2026-12-15: no-win arms on master after TASK-353/225/314/361/387/362/370
Variants `vm-tournament-small-nowin` (direct/none/frozen, 5 repeats, 1 ms LAN) and
`small-wg-nowin` (3 repeats, 20 ms LAN), graphviz, 46 ms / 9.3 MB/s upstream. % of direct, medians.
The upstream's nginx log now records `$msec $request_time`; results.json carries per run
`narinfo_first_start_ms`, `narinfo_last_end_ms`, `nar_first_start_ms`, `nar_last_end_ms`
(ms from the run's first upstream request).

| dir | rev | LAN | none c/w | frozen c/w | direct c/w ms | host load |
|---|---|---|---|---|---|---|
| 20261215T100223Z-...-small-nowin | c0a7909 | 1 ms | 107/94 | 110/95 | 3111/2719 | 1.5 -> 10 |
| 20261215T101748Z-...-small-nowin | 4cb1bb9 | 1 ms | 89/85 | 96/88 | 3576/3287 | 4 -> 7 |
| 20261215T102004Z-...-small-wg-nowin | 4cb1bb9 | 20 ms | 96/96 | 94/93 | 3341/2891 | 7 -> 6 |
| 20261215T102346Z-...-small (all arms) | 4cb1bb9 | 1 ms | 95/90 | 101/96 | 3346/2985 | 6 -> 8 |
(all arms run: half 86/102, full 61/61.) 20261215T100518Z small-wg-nowin is INVALID: direct cold
6.5-9.1 s while two lanes compiled (load 10 -> 13).

Pooled over both 1 ms nowin runs (10 cold each): direct median ~3405 ms, none ~3303 (97%),
frozen ~3449 (101%): within noise of direct. Single-run medians swing +-10 % with host load;
an interleaved direct/nix-p2p harness (TASK-352 AC#1) is what would tighten this.

Phases (cold, 4cb1bb9, 1 ms): Nix's narinfo phase ends later through the daemon (none
331-382 ms, frozen 283-403 ms, direct 251-301 ms: ~+80 ms), its NAR phase (first start -> last
end) is SHORTER through the daemon's 302s (none 2063-2790 ms, direct 2617-3344 ms). So the
fresh-connection-after-302 hypothesis is not what costs: the residual cold cost is in the narinfo
phase (~1-2 upstream RTTs), and the NAR phase gains it back.

## 2026-12-15 evening: load-invalid runs (kept as a record, do not cite)
Two attempts to measure with other host work present are INVALID and are recorded so
nobody re-cites them: the sampling-off A/B (exp-abs a724b04) ran while a Linux kernel
build loaded the host 2 -> 25 (mpv none rounds 102-160%, median 124%; the graphviz leg
112/109% at load 15-33); a small-paired baseline (1c6af44) at load 27-35 gave
none 106%, frozen 117% with rounds 96-140%. Host load, not nix-p2p, dominates these
numbers; the mpv sampling A/B and the frozen/none baselines must be re-run quiet.
Panel experiments still queued: upstream bandwidth sampling off (branch a724b04),
no public head start (TASK-391, 13df355, gates green under load: 90 suites except
one restart test fixed by settling the background write, a3dd362).

## 2026-12-16: the cold no-peer residual, isolated experiment by experiment
Paired cold (direct realised beside each nix-p2p run, AB/BA alternation), mpv 182 paths /
188 MiB, upstream 46 ms / 9.3 MB/s. Each experiment below changed ONE thing on master.

| experiment | upstream narinfos | paired cold none | load |
|---|---|---|---|
| master (sampling on, 302 NARs) | 274-306 | 114-136, median 122 | 13-18 |
| master + sampling retired + no public head start + absolute NAR URLs (933bf94) | 230-307 | 106-121, median 107 | 6-17 |
| + background admission off (23b9630) | 274-306 | 105-110, median 107 | 8-13 |
| + daemon narinfo disk cache + prefetch off (934f55a) | 182 | 101-104, median 103 | 1.6-4 |
| + prefetch off, cache on (04fdd43) | 182 | 102-106, median 104 | 2.6-7.8 |
| + in-flight shared both directions, cache+prefetch ON (TASK-395, 5df8b33) | **182** | **103-105, median 104** | 3.7-6.2 |

Mechanism checks (load-independent): nar_via_daemon = 0 bytes in every none/frozen cold run
on 933bf94+ (the daemon carries NO NAR bytes when no peer serves); upstream narinfo fetches
182 = exactly one per path after TASK-395 (was 274-306: the prefetcher double-fetched).

What remains: Nix itself waits 0.1-1.0 s between its last narinfo and its first NAR in the
daemon arm (direct: ~60 ms), with no requests in flight anywhere - from -vv logs and
tcpdump this is inside Nix (queryMissing bookkeeping with TWO substituters: the daemon at
priority 10 plus the upstream at 50; Nix opens both, per-path processing and per-cache
sqlite rows). The narinfo phase through the daemon is at PARITY (0.6 s vs 0.58-0.6 s
direct, from the daemon journal's NARINFO-SERVE spans). The delegation idea (404 the
narinfo when holdings prove no holder) would remove this but is UNSAFE for the custom-lag
case (TASK-387's holdings-lag recovery) - needs a trusted-absence tri-state first.
Invalid runs at load >= 12 are recorded above and in the 2026-12-15 evening section.

## 2026-12-16 final: after TASK-396 (proven-absent delegation)
Paired cold mpv none on landed master: rounds [124*,104,103,101,106] (*load spike to 9
mid-run; user builds), and the landing measurement [102,102,103,102,103] at load 5-7 -
cold median 102%. WARM none: 99-100% (Nix's negative narinfo cache takes the daemon out of
warm entirely; the cold cost is paid once per path per hour). Phase shape after delegation:
the daemon answers 182 fast loopback 404s and touches NOTHING else - Nix fetches narinfo
and NAR from the upstream itself; nar_via_daemon 0, daemon upstream narinfos ~0 (canary
only), NAR start gap 84-130 ms (direct ~60 ms).

CONCLUSION: the daemon-side levers are exhausted - zero NAR bytes, no double fetches, no
relay on the no-peer path. The remaining cold 1-4% per round is inside NIX: 182 loopback
404 requests, its per-path second-substituter processing and sqlite negative-cache inserts
for having ANY first substituter configured. The only way to make cold-none literally
100% is to put the upstream first in Nix's substituter order - which sacrifices the peer
win (full arm 57-62%) and thus the product. Warm is at/below direct; full peer is a 40+%
win; frozen/none cold are within 1-4% once per path per hour.

## 2026-12-16: the stub experiment - the residual isolated to the (necessary) probe
The evaluator asked for a fix or proof of unavoidability. The stub experiment answers it:
a TRIVIAL nginx 404 first substituter (valid nix-cache-info, 404 for everything else)
runs Nix's two-substituter path at **100% of direct** [97,100,100,100,100] (evidence/exp-stub).
So Nix's own two-substituter cost is ~0, and nix-p2p's remaining 102% [101,102,102,103,101]
is in the DAEMON's 404 path. Isolation by further experiment:
- Skipping the negative disk-cache write for delegated 404s (landed, f42fbd1; also a
  correctness fix - a delegated 404 is a statement about current LAN holdings, not about
  the upstream): no change (102%).
- Removing the per-hash LAN probe entirely (measurement-only branch): the tournament's own
  reachability canary FAILS - the probe IS the holdings-lag recovery (a peer-only path is
  found only because the daemon asks the peers that holdings ruled out). It is
  load-bearing and cannot be dropped.
CONCLUSION: cold no-peer = 102% [101-103] once per path per hour (warm 99-100%), of which
~0% is Nix's, ~2% is the per-hash probe that guarantees a freshly-built custom path is
still found when its consumer asks during admission. Removing it needs a protocol change
(batch asks / holdings-freshness signal) - filed as TASK-397 - not a shortcut.

## 2026-12-16: the 2% is the per-hash stream ask itself - exception proposal for the owner
After the stub experiment, two more levers were tried and measured NEUTRAL on the paired
tournament (evidence/task-397b, still 102% [101,102,103,103,101]): a 250 ms snapshot of
the metadata candidate list (saves 182 actor RPCs per cold burst) and metadata serve
slots 4->32 (Nix fetches up to 25 narinfos at once). Both landed - mechanically sound,
neutral on this benchmark. The measured residual is the 182 per-hash libp2p stream asks
themselves, serialized through the swarm actors on both sides.

PROPOSED EXCEPTION to the owner's never-slower rule, for acceptance:
- cold no-peer (the ONLY remaining over-direct arm): 101-103% of direct, median 102%,
  paid ONCE PER PATH PER HOUR (Nix negative-caches the delegated 404 for 3600 s; warm
  no-peer measured 99-100%).
- The 2% IS the holdings-lag recovery: the ask that finds a peer's freshly-built custom
  path while its holdings push is still in flight. Proven load-bearing (the tournament's
  own peer-only canary fails without it). Nix's own two-substituter floor is 100% (stub).
- Removing it needs a protocol change (batch asks / holdings-freshness signal) - TASK-397.
- Every other arm is at or below direct: full peer 57-62%, half 82-105%, warm 94-100%,
  frozen 100-102% (graphviz, quiet).
Alternative if the owner wants literal <=100% cold without protocol work: accept the batch
ask protocol change as a task (est. a day: new wire op `metadata/2` with n hashes per
stream, fall back to one-hash streams for older peers).

## 2026-12-16: REAL-HOST live-overhead (the deployed daemon on THIS host, real cache.nixos.org)
`just live-overhead narinfo` (texliveSmall, 40 never-requested paths) and `hitrate`, against
the DEPLOYED nix-p2p-daemon (unit up 19 h, binary /nix/store/98fmsjf2...-daemon-libp2p-0.0.1,
started 2026-12-15 15:02 - i.e. BEFORE every cold-path fix of this session):

  narinfo, sequential: direct p50 206 ms | control 259 ms | DEPLOYED DAEMON p50 713 ms (3.5x)
  concurrency 24:     direct p50 173 ms | control 216 ms | DEPLOYED DAEMON p50 2898 ms (17x)
  hitrate (7d): 0 peer NARs served; 180 directory misses, 6 lookups, 6 unreachable.

CONCLUSION: the deployed binary predates the session's cold-path overhaul (no delegation, no
public-head-start removal, in-flight double-fetching, upstream sampling proxy, and the
20 s unreachable stall). The VM/lab numbers after the fixes (parity to 102% on the worst arm)
do NOT describe this deployment until it is rebuilt. DEPLOYMENT UPDATE IS AN OWNER ACTION:
the unit is NixOS-generated (no sudo for the agent). Rebuild the host's nixos config with
this flake's current master and `nixos-rebuild switch`, then re-run `just live-overhead
narinfo` (the walk) - expected: daemon arm near the control arm. Raw logs:
evidence/task-347/live/.

## 2026-12-16: TASK-404 landed (store_quiet RAM-404) - first verification under load
The delegated 404 now answers from memory: consumer journal shows 131-147 instant 404s per
cold burst (p50 0-1 ms, fetch_ms=2) with the ask running only for the reachability canary
(8 lagged answers per run). upstream nar_via_daemon 0 everywhere. BUT the paired
tournament ran at host load 21->14 (user builds): arm none [102,104,103,109,103] median
103% vs direct - indistinguishable from the pre-404 102% measured at load 5-7. The
narinfo phase spans 1.6-5.2 s (direct ~0.6 s) even with instant 404s: Nix pays two
lookups per path (daemon 404 ~0.5 ms loopback + its own upstream fetch) plus ~40
upstream-served narinfos at ~50-100 ms. A QUIET paired run is still needed to measure the
true 102->? delta; queue it with the deployment walk (TASK-400).

## 2026-12-16: TASK-404 quiet verification - the 2% fully attributed at last
Quiet paired run (load 3.3-6.9): arm none [102,101,101,103,102] median 102%, warm 100%.
The RAM-404 works: 144-151 instant 404s per burst (p50 0 ms), zero upstream narinfos via
the daemon, the ask runs only for the reachability canary. So the asks are GONE - yet the
gap stayed 102%. Final attribution, from the consumer journal:
- ~28-40 narinfos per burst are paths the peer's store DOES contain (shared NixOS system
  deps of the closure: holders=1 -> the peer is a candidate). For those the race correctly
  runs; the peer's on-demand admission loses to the CDN (~95 ms vs LAN admission slower),
  the upstream 200 wins and the DAEMON RELAYS it (+50 ms vs Nix fetching it directly).
  28 race lines show holders=1; 35-47 upstream-served 200s per burst, spread through the
  burst (NOT a startup window).
- The remaining ~140 paths are instant 404s (the two-substituter floor: Nix asks the daemon,
  then fetches from its upstream substituter - the nginx stub measured this floor at 100%).
So cold no-peer 102% = floor (0 ms 404s) + the shared-deps relay (~250-330 ms on the
narinfo phase). The relay is the product working (a real peer chance was taken and lost to
a faster CDN); closing it would mean never giving the peer those chances. OPTIONAL lever,
filed: 302 the race-won upstream narinfo to the upstream (Nix re-fetches directly) - saves
~50 ms x ~40 paths ~ 0.9%, at the cost of a redirect per narinfo; marginal, not taken.

## 2026-12-16: TASK-406 measured and FALSIFIED - the 302 narinfo handoff is worse
The optional lever (302 the race-won upstream narinfo so Nix re-fetches it directly,
saving the ~50 ms relay on the ~40 shared-dep paths) was implemented, gated exactly like
the NAR redirect, and measured: arm none [103,103,104,104,103] median 103% (was 102%).
Mechanism (from the upstream log + the daemon journal): the upstream narinfo count rose
from ~190 to 234-254 - Nix RE-FETCHES every 302'd narinfo from the upstream, a full extra
serial round trip per race-won path. The relay it replaced was fetched by the daemon IN
PARALLEL inside the race, so its wall cost had been misattributed; the redirect cannot be
faster, only equal or worse. REVERTED (76e06a7). The exception stands as attributed:
two-substituter floor (0 ms 404s) + the shared-deps relay, both at their floor. The 1% is
the price of taking real peer chances; PRD exception is the correct record.
