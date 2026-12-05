## Result (agent, 2026-12-05) - In Progress: AC#2 (20/100 ms beyond noise), AC#3, AC#4 (2 of 3 runs) open

Rule (owner 2026-12-04): peer_fabric::transfer_stats::peer_known_slower (pure). A public path (upstream-signed) goes upstream only when every LAN holder is KNOWN slower for that NAR: latency_p + NarSize/bw_p >= latency_u + FileSize/bw_u, both bandwidths measured. Peer: median NAR TTFB + best bulk rate, else 3 x ping RTT + calibration (1 MB PRNG probe, /lan-bandwidth/1, after connect + every 60 s). Upstream: real NAR fetches, restored across restarts from <state>/link-memory. FileSize per NarHash from upstream narinfos, else running ratio. Only transfers >= 512 KiB measure bandwidth. Custom paths always LAN (never ask upstream first), optional --lan-min-peer-bandwidth -> 404. Holdings /lan-holdings/2 carry a custom set. Head start skipped when every holder is public and known slower at either end (1 B or 1 GiB). Applied in PeerFabricRawServe::will_serve_raw_sized and LanNarinfoSource (verdict Use / PreferUpstream / Refuse).

Commits: e352be9 (first rule, superseded), a03a3bd (owner rule, holdings v2, calibration), 92c0ee2 (capacity, link memory), cd367d5 (bulk-only bandwidth: fixes 1 ms regression), 94cf621 (candidates_ms log), 2de136d (either-end head-start skip), 0c3264a (quick variants, runner keeps journals); docs ba9d7a6 + 2de136d, PRD 9107971.

### VM tournament graphviz (medians of 3 unless "quick"; cold/warm % of direct; peer NARs c/w; load 1 min before/after)
| run | rev | none | half | full | full peer NARs | load |
|---|---|---|---|---|---|---|
| 1 ms master | d02c4d0 | 119/88 | 99/87 | 58/49 | 28/28 | 17.8/52 (cached output of the only master run; high load) |
| 1 ms | 92c0ee2 | 119/105 | 112/100 | 84/71 | 25/25 | 7.0/7.6 |
| 1 ms | cd367d5 | 119/94 | 111/93 | **59/54** | 28/28 | 9.3/6.5 |
| 20 ms master | d02c4d0 | 108/122 | 127/105 | 100/95 | 28/28 | 9.2/10.7 |
| 20 ms | cd367d5 | 108/93 | 134/162 | 130/128 | 0/0 | 6.6/17.5 |
| 20 ms quick | 0c3264a | - | 177/147 | 86/103 | 0/0 | 16.5/24.5 |
| 100 ms master | d02c4d0 | 108/100 | 153/141 | 276/279 | 16/19 | 11.7/25.7 |
| 100 ms | 92c0ee2 | 110/124 | 92/76 | 122/80 | 0/0 | 8.9/24.2 |
| 100 ms | cd367d5 | 120/123 | 128/99 | 114/100 | 0/0 | 11.3/9.4 |
### mpv 1 ms (full)
| rev | half | full | full NARs upstream c/w | load |
|---|---|---|---|---|
| TASK-335 baseline de77bd8 | 102/70 | 75/54 | - | 4.8/5.5 |
| TASK-335 after efcab5a (= master daemon) | 95/64 | 78/85 | - | 8.7/12.9 |
| 92c0ee2 | 119/115 | 75/70 | 29/35 | 7.6/7.0 |
| cd367d5 | 72/57 | 101/80 | 63/21 | 8.9/11.9 |
| 0c3264a quick (1 run) | - | 42/87 | 3/55 | 10.4/6.7 |
mpv full warm upstream NARs (quick run journal): 14 'libp2p NAR substream was NotOpened' + 13 'provider declined to serve' (peer serve gate busy under 16 jobs) + 1 stream error, then fallback; the cost rule overruled no LAN answer (207 LAN answers used). So AC#3 is limited by the peer serve path/gate (TASK-311 area) and by the per-NAR rule not splitting load across both links, not by the decision.
1 ms regression (92c0ee2 full 84/71, 3 NARs upstream): small upstream bodies arrive from socket buffers in one burst and read 17 MB/s on a 9.3 MB/s link; the 40 MB/s calibrated peer then was 'known slower' for NARs > ~10 MB raw (the critical path). Fix cd367d5: only >= 512 KiB transfers measure bandwidth; test small_bodies_do_not_measure_bandwidth.
20 ms: at cd367d5, 39 held narinfos still waited the 82-97 ms head start and 25 were then overruled: 'slower at every size' failed at the 1-byte end (3 x 20 ms RTT ~ upstream TTFB). Fix 2de136d (either end); quick run after it: all held narinfos head_start 0, full 86/103 (load 16-25). The 'none' arm (no peer holds anything) is itself 108-120% cold in every run including master: the lan-share daemon's own floor, not this rule.

### Calibration traffic
1 MB per LAN peer per (re)connection and per 60 s, each direction. Graphviz tournament runs: 12-14 probes per daemon per run (one per restart) = 12-14 MB each way over 3-5 min, vs 15 MiB per realise of closure; steady state ~17 KB/s per peer pair and direction. Measured probes: 1 ms LAN 20-100 MB/s (1 MB partly absorbed by socket buffers), 20 ms 5-9 MB/s, 100 ms 1.0-1.6 MB/s.

### lan-overhead (gates/)
| run | rev | load start/end | narinfo p50 full/healthy/unreachable vs direct | verdict |
|---|---|---|---|---|
| master (TASK-335, 175844Z) | d02c4d0 | ~24 | 84/95/85 vs 67 | FAIL |
| 1 | cd367d5 | 10.1/10.1 | 64/64/74 vs 73 | pass |
| 2 | cd367d5 | 10.1/12.6 | 71/104/165 vs 73 | FAIL (healthy, unreachable) |
| 3 | 94cf621 | 11.5/5.9 | 65/66/66 vs 65 | pass |
Run 2's slow narinfos had holders=0 head_start_ms=0 (the upstream fetch itself took 100-155 ms in the consumer daemon), so not the LAN head start or this rule; master's excess was the same shape (holders=0 head_start=0 on all 16 narinfo-phase requests).

### Gates (94cf621; cargo gates rerun on 0c3264a = 2de136d code: 1184 passed 0 failed, clippy/fmt/no-floats ok)
fmt ok; clippy -D warnings ok; cargo test --workspace 1183 passed 0 failed (an earlier run had a load-flaky proc-supervisor streaming test, untouched crate, passes alone 3/3); check-no-floats ok; e2e libp2p-lan-custom-private-bootstrap 38/38; libp2p-lan-custom-build 28/30 at load 7->20 ('sharing-disabled consumer' NAR 404 right after a daemon restart), rerun alone at load 11 passed. e2e not rerun on 2de136d.

### Open
* AC#2 at 20/100 ms: no peer NARs are used, but cold half/full are 114-134% (130% full at 20 ms at load up to 17) vs a 108-120% 'none' floor; a clean medians-of-3 run at 2de136d at load < 12 was not taken (time).
* AC#3: mpv warm 80-87%: peer serve declines / NotOpened under 16 parallel jobs; needs load split across links and the serve gate looked at.
* Nix store outputs of earlier runs were garbage-collected by someone; journals kept only from 0c3264a on (runner gzips them).
* master 1 ms 'before' is the cached output of a high-load run (same derivation); not re-runnable without deleting the output.
