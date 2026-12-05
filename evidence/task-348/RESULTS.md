# TASK-348: peer serve capacity under Nix's parallel downloads

Nix substitutes with `max-substitution-jobs = 16` (and `http-connections = 25`), checked with
`nix config show` on the host.

## Limits on the serve path (lan-share profile, master a21ea5d)

| bound | where | value | fired? |
|---|---|---|---|
| concurrent serves (count) | artifacts/profile-budget-v1.json `concurrent_serves_count`; fabric-libp2p/src/swarm.rs `accept_loop_core` | 64 | no |
| in-flight NAR bytes | daemon-core/src/operator.rs:507 -> fabric-libp2p/src/nar.rs `admit_plan` | 1 GiB | no |
| upload rate | profile `upload_rate_bytes_compressed_wire_per_window`; daemon-core/src/upload_ledger.rs | 128 MiB / 1 s | no |
| serve amplification (process serves > 4 MiB, charged 2 x NarSize at spawn) | daemon-core/src/operator.rs:525-527 (`derive_max_bytes_*`) | 1 GiB/min per peer, 4 GiB global | **yes: every Busy decline** |
| yamux streams / negotiation | swarm.rs `yamux::Config::default` | libp2p defaults | not involved |

All three byte bounds answer `DeclineReason::Busy`, which the consumer prints as "serve
in-flight budget is full" whichever fired; the holder logged nothing at info. Target
`serve_decline=debug` now names the bound (`bound="amplification"|"upload_rate"|"inflight_bytes"`),
and the VM tournament counts each per realise.

## Causes

1. **'provider declined to serve'** = the amplification cap. At 1 GiB/min (~8.5 MiB/s of raw
   NARs per peer) one mpv closure realised twice within a minute exceeds it. Raised to
   8 GiB/min per peer, 16 GiB global (~68 MiB/s raw).
2. **'substream NotOpened'** = the consumer dialing **itself**: provider `4bd7840c…` decodes
   from the consumer's own PeerId. After the cold realise the consumer announces the paths,
   `fresh_store` deletes them, and the warm realise finds 2 records (peer + self). A kad
   peer-routing miss on self each time. Fix: never use this node's own provider record
   (NAR fetch and the narinfo raw rewrite).
3. **Holder serve CPU**: process serves ran 1-24 MB/s per stream, all zstd. On this host a
   27 MiB NAR costs zstd -3 221 ms, nix-store --dump 44 ms, BLAKE3 16 ms, sha256 13 ms.
   Fix: ask for raw NARs when the smallest ping RTT is <= 5 ms. Calibration could not draw
   that line (1 ms LAN read 9-34 MB/s under load, 20 ms 6-20 MB/s) and neither could the
   smoothed RTT (pings queue behind bulk data on the same connection).
4. **'LAN holder stopped answering'** (60 fallbacks in iter2): a holder that is busy sending
   us NARs answers pings and metadata requests late and turned overdue or suspect. Fix:
   received NAR bytes count as liveness (`PeerLiveness::data_received`); a frozen peer
   sends nothing and is still caught.
5. Harness: under load 27-41 the peer's admission of the closure took 94 s, and
   `peer_holds` returned after a 6 s quiet gap with most paths unheld (iter3 invalid). It now
   waits for every path's publication (30 s quiet fallback, 600 s cap).

## Runs (quick-mpv: direct + full, 1 run, 1 ms LAN, 46 ms / 9.3 MB/s upstream)

| run | rev | full cold/warm % of direct | NARs upstream c/w | declines | fallbacks | daemon CPU ms consumer c/w; peer c/w | load before / after |
|---|---|---|---|---|---|---|---|
| TASK-341 | 0c3264a | 42/87 | 3/55 | 13 | 27 | - | 10.4 / 6.7 |
| iter1 | 76756c4 | 127/66 | 80/70 | 7 (amplification) | 21 | 17600/6707; 22557/8569 | 10.4 / 18.2 |
| iter2 | a72b53b | 124/108 | 97/85 | 0 | 84 | 12689/11881; 18217/19333 | 36.9 / 27.8 |
| iter3 | b4c8022 | invalid (peer not yet holding) | 179/179 | 0 | - | - | 27.2 / 40.9 |
| iter4 | 2d74517 | 160/135 | 41/33 | 0 | 4 | 16831/16399; 27374/27482 | 17.5 / 28.7 |
| iter5 | 58b29ef | **71/61** | 13/13 | 0 | 0 | 16533/11873; 17952/17177 | 12.2 / 9.8 |

Direct-arm daemon CPU in the same runs: consumer 0.6-7.4 s, peer 0.2-1.4 s per realise.

## Final: mpv direct + half + full, medians of 3 (vm-tournament-mpv-serve, 58b29ef code)

final/20261205T103348Z, load 8.6 before / 14.5-23 after (TASK-352 stress-ng ran just before).

| arm | cold ms | warm ms | cold/warm % | NARs upstream c/w | NARs peer c/w |
|---|---|---|---|---|---|
| direct | 23632 | 23284 | 100/100 | 182/182 | 0/0 |
| half | 24346 | 19568 | 103/84 | 114/100 | 74/82 |
| full | 31919 | 22564 | 135/96 | 97/146 | 92/36 |

Serve side over all 18 realises: 0 Busy declines (any bound), 0 NotOpened, fallbacks 35
(19 'stopped answering' under load, 13 'no usable offer', 3 holdings). The full arm lost in
the NARINFO phase, not the serve path: 482 narinfos with a known LAN holder came from the
upstream (the LAN metadata answer lost the head start; 39 more overruled by the cost rule),
and the warm realises reuse Nix's narinfo cache from the cold ones, so those NARs went to
the upstream (146 warm) without asking the peer. iter5 (one run, load 12 -> 10) had 71/61
with 169/182 from the peer; the difference is load and the narinfo race, not declines.

## Gates (58b29ef code)
fmt ok; `just lint` 18/18; `just test` rc 0, 1191 passed 0 failed (just-test.log); e2e
libp2p-lan-custom-build 37/37 and libp2p-lan-custom-private-bootstrap 38/38 under the shared
measurement lock (e2e.log, load 6.2 -> 15.8). An earlier e2e attempt was killed (signal 15)
before its first scenario finished (e2e-killed-1.log). `just lan-overhead` not run (time).

## Open

* AC#1 (full warm <= 54% of direct): not met. 61% in one run (iter5), 96% in the medians of 3
  (load 9-23). The remaining loss is the narinfo race under load: the LAN metadata answer of
  a busy holder loses to a 46 ms upstream, and the per-NAR cost rule then sees a CPU-bound
  holder (3-20 MB/s per stream raw) as slower than the upstream's compressed bytes.
* none/frozen arms were not rerun (time).
* Serve CPU is still high with raw NARs: peer daemon ~17-18 s and consumer ~12-17 s per full
  realise; per-stream serve 3-20 MB/s (median 4). Candidates: two `nix-store --dump` passes +
  BLAKE3 per process serve; the in-process dump (<= 4 MiB) runs synchronously in
  `Libp2pCatalogProbe::probe` on a tokio worker; the consumer's LAN admission verifies every
  newly substituted path while Nix is still substituting (also 0.6-7 s in the direct arm) ->
  TASK-352.
* 13 NARs per realise still went upstream in iter5 with no decline or fallback (holders
  unknown for them); not investigated.
* 'substitution_aborted' counts ~1 per peer-served NAR with bytes = full size: looks like a
  false positive in the abort accounting (also on master), not investigated.
* The 5 ms raw threshold assumes a LAN at <= 5 ms min RTT is faster than zstd-3 on the
  holder. A slow Wi-Fi link (< ~30 MB/s) at low RTT would now get raw NARs.
* The Busy decline string stays "serve in-flight budget is full" for every bound: scripts
  match on it (lan_overhead.py, live_overhead.py).
