---
id: TASK-348
title: Peer serve capacity under Nix's parallel downloads
status: In Progress
assignee: []
created_date: '2026-12-05T02:16:00Z'
updated_date: '2026-12-18T12:01:00Z'
labels:
  - performance
  - lan-share
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by TASK-341 (mpv, 1 ms LAN, peer holds the closure): warm realise 80-87% of direct against 54% earlier; the upstream NARs were 13 'provider declined to serve' (the peer's serve gate is full under 16 parallel jobs) and 14 'substream NotOpened', each followed by fallback. Make a holder serve the parallelism Nix actually uses (serve gate size, substream limits, yamux settings), and split load between peer and upstream when the peer is saturated.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 mpv full warm <= 54% of direct at 1 ms LAN
- [x] #2 No 'declined to serve' or 'NotOpened' fallbacks at Nix's default parallelism with one healthy peer
- [x] #3 Cause and limits documented
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
## Findings (agent)
Limits on the serve path (lan-share), all at master a21ea5d:
| bound | where | value | fired in mpv full? |
|---|---|---|---|
| concurrent-serve count | artifacts/profile-budget-v1.json concurrent_serves_count; fabric-libp2p/src/swarm.rs accept_loop_core (~3431) | 64 | no (Nix opens 16: max-substitution-jobs=16, http-connections=25) |
| in-flight NAR bytes | daemon-core/src/operator.rs:507 -> nar.rs admit_plan | 1 GiB | no |
| upload rate | profile upload_rate_bytes_compressed_wire_per_window, daemon-core/src/upload_ledger.rs | 128 MiB / 1 s | no |
| serve amplification (2x NarSize per process serve > 4 MiB) | daemon-core/src/operator.rs:525-527, charged in nar.rs prepare_process_outboard | 1 GiB/min per peer, 4 GiB global | YES: all 'declined' (7 of 7 in iter1 warm) |
| yamux streams | swarm.rs:4259 yamux::Config::default | libp2p default | not involved |
All Busy declines show on the consumer as 'serve in-flight budget is full' (DeclineReason::Busy covers upload-rate, in-flight and amplification); the peer logged nothing at info. Added target serve_decline=debug naming the bound.
'substream NotOpened' (14 in TASK-341 quick mpv): provider 4bd7840c... = the CONSUMER's own NodeId (decoded from its PeerId). After the cold realise the consumer announces the paths; fresh_store deletes them; the warm realise discovers 2 records (peer + self) and dials itself -> kad peer-routing miss. Not yamux. Fix 76756c4: never use this node's own record (fetch and raw rewrite), test own_provider_record_is_never_a_source (bites on revert).
Serve CPU (iter1 journal): process serves ran 1-5 MB/s per stream cold, 10-24 MB/s warm, all zstd (wire 21-56%). Host measurement, 27 MiB NAR: zstd -3 221 ms, nix-store --dump 44 ms, b3sum 16 ms, sha256 13 ms: zstd is ~5x everything else. Peer daemon CPU 22.6 s per cold full realise. Fix a72b53b: offer zstd only when the peer's best calibration is < 32 MB/s (unknown -> zstd), peer_fabric::transfer_stats::offer_zstd.
Amplification cap raised to 8 GiB/min per peer, 16 GiB global (~68 MiB/s raw sustained per peer; 1 GiB was ~8.5 MiB/s raw, below the upstream's raw-equivalent rate).
Also seen (not this task): consumer daemon CPU 6.0/5.4 s per realise even in the DIRECT arm (iter1): the consumer's LAN store admission verifies every newly substituted path (453 'LAN custom metadata published with verified store supply' over the run) while Nix is still substituting -> TASK-352. 'LAN holder stopped answering while the stream opened' 7x in iter1 cold: liveness under CPU load.
### iter1 (76756c4, quick-mpv, load 10.4 -> 18.2)
| arm | cold ms | warm ms | cold/warm % | NARs upstream c/w | consumer CPU ms c/w | peer CPU ms c/w |
|---|---|---|---|---|---|---|
| direct | 31566 | 24072 | 100/100 | 182/182 | 6044/5375 | 1243/1396 |
| full | 40386 | 16089 | 127/66 | 80/70 | 17600/6707 | 22557/8569 |
cold full: 271 of 288 narinfos from upstream (LAN answer lost the 30-58 ms head start: peer CPU-bound) -> 80 NARs upstream.

## Iterations (quick-mpv: direct+full, 1 run, 1 ms LAN; cold/warm % of direct within the run)
| run | rev | change | full c/w % | NARs upstream c/w | peer declines (bound) | fallbacks (cause) | consumer/peer daemon CPU ms c/w | load before/after |
|---|---|---|---|---|---|---|---|---|
| TASK-341 quick | 0c3264a | - | 42/87 | 3/55 | 13 (amplification, then unlogged) | 27 (13 declined, 14 self NotOpened) | - | 10.4/6.7 |
| iter1 | 76756c4 | no self records; decline logging | 127/66 | 80/70 | 7 amplification (warm) | 13+8 | 17600/6707, 22557/8569 | 10.4/18.2 |
| iter2 | a72b53b | +zstd by calibration, amp. 8/16 GiB | 124/108 | 97/85 | 0 | 84 (60 'LAN holder stopped answering') | 12689/11881, 18217/19333 | 36.9/27.8 |
| iter3 | b4c8022 | +data=liveness, zstd by srtt | INVALID: peer not yet holding (admission 94 s at load 27-41) | 179/179 | 0 | - | - | 27.2/40.9 |
| iter4 | 2d74517 | +harness waits for publications | 160/135 | 41/33 | 0 | 4 | 16831/16399, 27374/27482 | 17.5/28.7 |
| iter5 | 58b29ef | +raw by MIN ping RTT | **71/61** | 13/13 | 0 | 0 | 16533/11873, 17952/17177 | 12.2/9.8 |
iter2: calibration read 9-34 MB/s at 1 ms under load (and 6-20 MB/s at 20 ms in TASK-341), so it could not pick the codec; zstd stayed on. iter4: smoothed ping RTT under load is inflated by pings queueing behind the bulk NAR data, so zstd stayed on again (wire 21-44%). iter5: min ping RTT -> raw (wire 100%), per-stream 3-20 MB/s (median 4), 169/182 NARs from the peer, 0 NotOpened / declined. Liveness fix (iter3+) took 'stopped answering' fallbacks from 60 to 0-1.
Remaining 13 upstream NARs c/w in iter5: holders unknown for them (not a decline, not a fallback).

## Final (agent): medians of 3, mpv direct/half/full, vm-tournament-mpv-serve at 58b29ef code, load 8.6 -> 14.5-23
| arm | cold/warm % of direct | NARs upstream c/w | NARs peer c/w |
|---|---|---|---|
| direct | 100/100 (23632/23284 ms) | 182/182 | 0/0 |
| half | 103/84 | 114/100 | 74/82 |
| full | 135/96 | 97/146 | 92/36 |
18 realises: 0 Busy declines (any bound), 0 NotOpened. Full lost in the narinfo phase: 482 held narinfos came from upstream (LAN answer lost the head start under load; 39 overruled), and warm reuses Nix's cached narinfos, so those NARs went upstream without asking the peer. iter5 (1 run, load 12->10): 71/61, 169/182 from the peer.
Gates on 58b29ef code: fmt ok; just lint 18/18; just test rc 0, 1191/0; e2e libp2p-lan-custom-build 37/37, libp2p-lan-custom-private-bootstrap 38/38 (inside flock). just lan-overhead NOT run (time).
AC#1 NOT met (61% one run; 96% medians of 3 under load). AC#2 met (0 declined / 0 NotOpened over iter5 + final, 26 peer realises). AC#3 met (evidence/task-348/RESULTS.md).
Open: narinfo race under load (busy holder's LAN metadata answer slower than upstream), holder serve CPU with raw NARs (two dumps + BLAKE3, in-process dump on a tokio worker), consumer admission CPU during the realise (TASK-352), 13 unexplained upstream NARs per realise, lan-overhead gate, none/frozen arms.

## Review (gpt, argon, opus on 05d8a73) and fixes on integrate-348-352 (agent)
Fixes, each with a test that fails without it (evidence/integrate-348-352/RESULTS.md):
* e94f376 liveness: data_received no longer touches a DOWN peer (a failed ping after buffered data flipped it UP without a ping and without the kad re-add) and no longer clears suspect (only a metadata answer or ping_ok does); LivenessReader reports at most every 100 ms. Tests data_never_brings_a_down_peer_back, data_does_not_clear_suspect, a_frozen_peer_without_data_still_goes_overdue_and_down, received_nar_data_keeps_a_busy_peer_from_going_overdue_or_down.
* b93cccf raw-NAR rule: rtt/srtt/min_rtt forgotten on the last disconnect and when the remote host changes. Test a_new_path_forgets_the_old_rtts.
* 3ae1fc5 sampling: staleness and the claim window are checked before wire bytes and the holders closure; tests use injected TransferStats, not the global. Test holders_are_not_looked_up_while_sampling_is_closed.
* b0c94cd redirect: --no-nar-redirect (NixOS libp2p.narRedirect, default true); redirect only under lan-share on a loopback --listen, otherwise proxy and log why. nar-redirect-vm-test covers http 127.0.0.1 -> https upstream (test CA in the VM only): Nix 2.34.8 follows it (HTTP/2 on :443). The e2e harness listens on 0.0.0.0, so e2e now runs the proxy path.
Gates on b0c94cd: fmt ok; just lint 18/18; just test rc 0 (1211/0); nar-redirect-vm-test ok; e2e libp2p-lan-custom-build 37/37, libp2p-lan-custom-private-bootstrap 38/38 (inside the measure lock).
Quick tournaments on b0c94cd (one repeat, load 28-46): graphviz 20 ms all arms <= direct (none 67/83, half 73/40, full 52/45, frozen 89/40 %; 0 peer NARs, peer known slower). mpv 1 ms: none 120/101, half 195/204, full 199/142, frozen 83/97. A/B the same on 05d8a73 (load 28-33): half 229/184, full 193/105, frozen 152/110: the mpv half/full penalty predates the fixes; full-arm raw misses rose 0 -> 170 (holder unusable at NAR time) but the 05d8a73 full arm asked the peer for only 19 NARs; needs paired medians.
Not addressed (out of scope here): RTT is not bandwidth (raw on slow low-RTT Wi-Fi); serve caps not exposed as flags; uncorrelated .nar tokens still go upstream (predates); redirect with upstreamRelay goes to the loopback relay; 302 counted by record_upstream_serve; owner rule "never slower under load" still unmet (AC#1 interleaved harness, TASK-310/353 raw-miss 404s).

Paired NixOS VM job 28213 at c801f07, median of three with 1 ms LAN. Full warm 15012 ms versus direct 23365 (64.25 percent), master 6f34981 full warm 19579. Full cold 17545 versus direct 23922. Full peer NAR count fell from 157/173 to 127/129 cold/warm. AC1 at 54 percent remains open. Runner load varied. Re-confirm current HEAD and actual peer selection before further tuning.
<!-- SECTION:NOTES:END -->
