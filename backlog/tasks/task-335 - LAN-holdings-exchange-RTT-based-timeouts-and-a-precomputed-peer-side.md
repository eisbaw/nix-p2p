---
id: TASK-335
title: LAN holdings exchange, RTT-based timeouts and a precomputed peer side
status: In Progress
assignee: []
created_date: '2026-12-03T22:44:00Z'
updated_date: '2026-12-04T18:12:00Z'
labels:
  - performance
  - lan-share
  - design
dependencies:
  - TASK-332
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
OWNER DECISION 2026-12-03: exchanging a holdings list is allowed WITHIN the trusted lan-share pool (LAN-confined, trusted keys) only; it remains forbidden for public-share (no-enumeration rule unchanged there). Each pool peer pushes a compact set of the store hashes it can serve (exact sorted truncated hashes, or a binary-fuse/Bloom filter), then deltas; lookups become local memory probes, and a false positive or a GC'd path only costs a confirmed fetch that falls back. Per-peer timeouts become max(20 ms, 4 x smoothed RTT), with the existing backoff. Peer side answers from an incrementally maintained index with pre-signed narinfos and per-path locks instead of a store scan under the global lock (covers TASK-309 AC#3).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Decision recorded in PRD.md and docs (lan-share only; no_enumeration still holds for public-share)
- [x] #2 Lookup for 'which LAN peer has X' is a local probe; no per-request network round trip
- [x] #3 Peer answers a metadata request without scanning /nix/store or verifying a NAR per request
- [x] #4 Timeouts derived from measured RTT; a WireGuard peer at 20-100 ms RTT is not cut off
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
## Result (agent, 2026-12-04)

Design: docs/lan-holdings.md; PRD privacy invariant carries the owner exception. Holdings push protocol `/nix-p2p/<scope>/lan-holdings/1` (fabric-libp2p/src/holdings.rs), LAN-confined only, LAN-provenance connections only; full set then deltas, 8-byte ack, 200 ms diff tick, 10 s keepalive. Two encodings behind HoldingsSet: exact sorted 64-bit blake3 fingerprints, in-house Bloom (10 bits/item, 7 probes). Probes: LanNarinfoSource asks only peers whose list holds the store hash (non-pushing peers as before; holdings-skipped peers asked once on an upstream miss); PeerFabricRawServe decides from the pushed lists only (PeerFabric::listed_holders, no kad); NAR resolve falls back at once when no live listed holder exists (known_holders) and stops waiting when every listed holder becomes unusable. Peer side: store index (hash -> name + inode, relisted only on mtime change, spaced 20x the listing time), pre-signed answers, per-path and per-NarHash locks, background admission of new store paths once the store is quiet 2 s (not-valid-yet paths retried <= 10x). RTT: head start = slowest candidate max(20 ms, 4 srtt) (250 ms unmeasured, 0 without candidates); peer overdue after 1 s ping interval + its RTT timeout + 100 ms; peer suspect when a LAN metadata request outlives its RTT timeout (request keeps running; any answer clears it).

### VM tournament before/after (exact), medians of 3, cold/warm (evidence/task-335/tournament-before-after.md has CPU, settle, load)
| run | closure (fetched) | arm | cold ms | warm ms | vs direct c/w | peer NARs c/w | LAN narinfos c/w 
|---|---|---|---|---|---|---|---
| before | graphviz (28) | direct | 3075 | 2601 | 100%/100% | 0/0 | 0/0 
| before | graphviz (28) | none | 3486 | 2587 | 113%/99% | 0/0 | 0/0 
| before | graphviz (28) | half | 3163 | 2201 | 102%/84% | 13/14 | 11/0 
| before | graphviz (28) | full | 2252 | 1446 | 73%/55% | 27/28 | 24/0 
| before | graphviz (28) | frozen | 9553 | 2884 | 310%/110% | 0/0 | 0/0 
| after | graphviz (28) | direct | 3788 | 3268 | 100%/100% | 0/0 | 0/0 
| after | graphviz (28) | none | 4531 | 2524 | 119%/77% | 0/0 | 0/0 
| after | graphviz (28) | half | 3087 | 2193 | 81%/67% | 14/14 | 14/0 
| after | graphviz (28) | full | 2164 | 1741 | 57%/53% | 28/28 | 28/0 
| after | graphviz (28) | frozen | 3859 | 2925 | 101%/89% | 0/0 | 0/0 
| before | mpv (182) | direct | 23502 | 22909 | 100%/100% | 0/0 | 0/0 
| before | mpv (182) | none | 24578 | 22981 | 104%/100% | 0/0 | 0/0 
| before | mpv (182) | half | 24063 | 16108 | 102%/70% | 16/25 | 5/0 
| before | mpv (182) | full | 17652 | 12439 | 75%/54% | 53/62 | 21/0 
| before | mpv (182) | frozen | 32291 | 22657 | 137%/98% | 0/0 | 0/0 
| after | mpv (182) | direct | 23661 | 22945 | 100%/100% | 0/0 | 0/0 
| after | mpv (182) | none | 24521 | 23063 | 103%/100% | 0/0 | 0/0 
| after | mpv (182) | half | 22667 | 14885 | 95%/64% | 80/85 | 106/0 
| after | mpv (182) | full | 18663 | 19550 | 78%/85% | 159/155 | 207/0 
| after | mpv (182) | frozen | 24300 | 23099 | 102%/100% | 0/0 | 0/0 
| before | texliveSmall (413) | direct | 16711 | 15574 | 100%/100% | 0/0 | 0/0 
| before | texliveSmall (413) | none | 27891 | 15766 | 166%/101% | 0/0 | 0/0 
| before | texliveSmall (413) | half | 23795 | 12790 | 142%/82% | 44/81 | 14/0 
| before | texliveSmall (413) | full | 19832 | 10521 | 118%/67% | 168/220 | 50/0 
| before | texliveSmall (413) | frozen | 38941 | 15612 | 233%/100% | 0/0 | 0/0 
| after | texliveSmall (413) | direct | 17023 | 15815 | 100%/100% | 0/0 | 0/0 
| after | texliveSmall (413) | none | 19817 | 17447 | 116%/110% | 0/0 | 0/0 
| after | texliveSmall (413) | half | 14904 | 11415 | 87%/72% | 206/206 | 87/0 
| after | texliveSmall (413) | full | 12052 | 9114 | 70%/57% | 393/411 | 168/0 
| after | texliveSmall (413) | frozen | 23355 | 15567 | 137%/98% | 0/0 | 0/0 
Host load 1 min before/after: before small 2.0/4.8, mpv 4.8/5.5, large 7.1/23.1 (heavy); after small 9.0/9.2, mpv 8.7/12.9, large 12.5/12.1. Before CPU columns are invalid (first harness misread systemctl).
Reading: peer-served NARs mpv 53/62 -> 159/155, texliveSmall 168/220 -> 393/411, graphviz 27/28 -> 28/28. Frozen: graphviz 310% -> 101%, mpv 137% -> 102%, texlive 233% -> 137% cold. Large full 118%/67% -> 70%/57%. mpv full warm regressed 54% -> 85%: see link probe.
LAN-answered narinfo p50/p90 (tournament-journal.md): mpv 124/237 -> 52/108 ms, texlive 211/537 -> 34/111 ms.

### Bloom, WireGuard (small closure)
| bloom | graphviz (28) | direct | 5226 | 2813 | 100%/100% | 0/0 | 0/0 
| bloom | graphviz (28) | none | 5141 | 2781 | 98%/98% | 0/0 | 0/0 
| bloom | graphviz (28) | half | 3336 | 2548 | 63%/90% | 14/14 | 14/0 
| bloom | graphviz (28) | full | 1894 | 1624 | 36%/57% | 28/28 | 28/0 
| bloom | graphviz (28) | frozen | 3753 | 2900 | 71%/103% | 0/0 | 0/0 
| wg20 | graphviz (28) | direct | 4099 | 3328 | 100%/100% | 0/0 | 0/0 
| wg20 | graphviz (28) | none | 4011 | 3042 | 97%/91% | 0/0 | 0/0 
| wg20 | graphviz (28) | half | 4943 | 3314 | 120%/99% | 13/14 | 10/0 
| wg20 | graphviz (28) | full | 6461 | 5951 | 157%/178% | 26/27 | 14/0 
| wg20 | graphviz (28) | frozen | 4459 | 3397 | 108%/102% | 0/0 | 0/0 
| wg100 | graphviz (28) | direct | 4423 | 3470 | 100%/100% | 0/0 | 0/0 
| wg100 | graphviz (28) | none | 3920 | 3385 | 88%/97% | 0/0 | 0/0 
| wg100 | graphviz (28) | half | 5610 | 3598 | 126%/103% | 5/3 | 3/0 
| wg100 | graphviz (28) | full | 13578 | 11760 | 306%/338% | 24/24 | 5/0 
| wg100 | graphviz (28) | frozen | 4126 | 3946 | 93%/113% | 0/0 | 0/0 
Loads: bloom 5.7/7.8; wg20 25/28, wg100 28/29 (heavy). AC#4: a 20 ms and a 100 ms LAN peer is not cut off (26/27 and 24/24 NARs from the peer in full), but using it is slower than a 46 ms upstream (157% / 306%): the LAN answer wins the race and commits the NAR to the peer.

### Exact vs Bloom (holdings-bench.txt, release, host load ~10-15)
| n paths | exact full bytes | bloom full bytes | memory/peer exact/bloom | build+encode exact/bloom | 1% delta apply exact/bloom | probe hit/miss | FP rate exact/bloom |
|---|---|---|---|---|---|---|---|
| 28 | 468 | 102 | 448/80 B | 1/2 us | 2/1 us | ~150-250 ns | 0 / 0.62% |
| 182 | 2932 | 486 | 2.9/0.5 KB | 6/28 us | 7/2 us | ~150-320 ns | 0 / 0.76% |
| 496 | 7956 | 1270 | 7.9/1.2 KB | 16/28 us | 6/1 us | ~130-550 ns | 0 / 0.90% |
| 10k | 160 KB | 25 KB | 160/25 KB | 0.5/0.6 ms | 0.2/0.01 ms | ~180-300 ns | 0 / 0.84% |
| 50k | 800 KB | 125 KB | 800/125 KB | 2.5/3.0 ms | 1.2/0.03 ms | ~160-280 ns | 0 / 0.83% |
| 150k | 2.4 MB | 375 KB | 2.4 MB/375 KB | 7/15 ms | 5/0.1 ms | ~160-360 ns | 0 / 0.84% |
Deltas are 16 B per changed path in both (Bloom ignores removals until a full resend). VM: full-set bytes on the wire 788 (exact) vs 150 (Bloom) for ~48 servable paths; realise results equal within noise.
**Default: exact.** The servable set is bounded by the announce budget (<= 4096 paths = 64 KiB full set, sent once per connection); per-probe cost is the same; and a Bloom false positive is not free: on the raw-serve path it rewrites a narinfo to raw for a NAR no peer serves (failed peer fetch + Nix retry). Bloom only pays off for >100k-path lists on a slow link, which the budget rules out today.

### Profile
Daemon CPU per realise from systemd (after, mpv): peer 6-15 s (background verification of new paths dominates: texliveSmall 460 paths took 108 s of admission batches, ~235 ms per path for dump+sha256+blake3+announce; announce ~40% of that), consumer 3-14 s (it also verifies what it fetched once the store is quiet). Peer daemon memory 40-85 MB. Store index: VM 877-1741 entries in 16-105 ms; host /nix/store 132k entries listed in 199-333 ms (hence the 20x spacing). Exchange bandwidth: one full set per (re)connection (exact 20 B + 16 B/path: mpv 16 full sets / 35.8 KB over the whole run, texlive 14 / 58.7 KB), deltas 16 B per changed path, 26 B keepalive per 10 s. Flamegraph of the encoding bench (profile/) shows malloc/free and blake3 dominating; nothing protocol-level.

### Link probe (mpv, probe/, host load 20-28)
VM LAN iperf3 29.1 MB/s (1 stream) / 35.9 MB/s (8); upstream iperf3 8.49 / 8.57 MB/s: the tc rate is per interface, not per connection. Daemon peer NAR path: largest NAR 143 MB raw in 10.9 s (13.1 MB/s); next 7 (183 MB) in parallel 8.4 s (21.8 MB/s). The same largest NAR from upstream compressed (56.6 MB) took 6.9 s. So with ~85% of NAR bytes on the peer (raw, 2.5-3.3x the compressed size) the peer path is the bottleneck; the baseline used both links in parallel. peer_beats_upstream compares peer raw bytes/s with upstream compressed bytes/s on the same NarSize, biased to the peer by the compression ratio. Not changed here: a fix needs the compressed size at the LAN-narinfo race (follow-up; relates to TASK-334/337).

### Gates
fmt, clippy -D warnings, cargo test --workspace (1161 passed at load 4-13; at load 20-28 NAR timing tests in fabric-libp2p fail even alone, untouched code), check-no-floats, e2e libp2p-lan-custom-build 37/37 and -private-bootstrap 38/38 (efcab5a), check-commit-msg. scripts/check-source-guard.py fails on NIX_P2P_NARINFO_TIMING in lan_metadata.rs, pre-existing on de77bd8.
lan-overhead: the unreachable stall (narinfo p50 5081 ms) was not a regression: base de77bd8 = master 769f93a daemon code gives 5311 ms (gates/lan-overhead-base-unr.txt). Cause: a LAN-connected peer that never pushes holdings (the content-free bootstrap router) made the raw-serve decision fall back to kad, which waited 5 s on the just-frozen peer. Fixed in 730d501 (raw-serve from pushed lists only; suspect on unanswered request) with tests known_holdings_answer_without_consulting_the_directory (router case) and an_unanswered_request_makes_the_peer_suspect_until_it_answers. After: unreachable narinfo p50 62/90/84 ms, realise 712/721/705 vs direct 706/663/673. The gate still FAILS in 2 of 3 runs on 10-25 ms narinfo differences, as does the control arm (no p2p) in 2 of 3 runs: below this shared host's noise. Base full narinfo p50 was 100 ms (after: 78/77/89).

### Open
Compression-aware scheduling between peer and upstream (mpv warm, WG peers); servable set bounded by the announce budget with no eviction; paths present before daemon start are admitted on demand only; background verification CPU on consumers; lan-overhead gate margin vs host noise; mpv Bloom run not done.

2026-12-04 orchestrator: merged into master (b51c9a4). lan-overhead gate now uses max(5%, 10 ms, |control - direct|) (4108e02); on master at load 24 it still fails on narinfo p50 for full/healthy/unreachable by +17-28 ms (control within 1-3 ms of direct), consistent with the 20 ms minimum LAN head start. Carried into TASK-341 (peer vs upstream per NAR, incl. when the head start is worth it). Left In Progress until that gate passes.
<!-- SECTION:NOTES:END -->
