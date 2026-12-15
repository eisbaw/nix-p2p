---
id: TASK-353
title: A half-holding peer stalls a realise for tens of seconds
status: Done
assignee: []
created_date: '2026-12-05T15:06:00Z'
updated_date: '2026-12-15T09:08:00Z'
labels:
  - performance
  - lan-share
dependencies:
  - TASK-310
  - TASK-339
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found by TASK-352 (evidence/task-352/RESULTS.md, 'Half-arm stall'). VM tournament half arm, cold: graphviz 1 ms 47.9 s (605% of direct, after the redirect) and graphviz 20 ms 30.8 s (940%, master daemon). The consumer commits to raw NARs that the peer is still admitting. On the peer each 'LAN custom metadata published' costs verified_ms 12-17 s plus announce 5-14 s, serially, under host load, and the tournament's peer_holds settle rule (6 s without a new publication) ends inside that. The consumer nevertheless sees holders=1, gets the LAN narinfo in ~7 ms (from_lan=true, head_start_ms=20), rewrites it to raw and asks for the raw NAR. kad get_providers is terminal in 5-8 ms, yet PeerFabricNarSource logs 'discovered N provider record(s)' 5-38 s later (NAR-HEADERS headers_ms 5674/10513/29119/38421), each ~1.5 s after the peer publishes that path. That outlives the 5 s DiscoveryBudget deadline with no 'p2p miss', so the wait is in phase 2 (get_record, fabric-libp2p/src/directory.rs resolve) or in the peer answering only once admission finishes. In the master 20 ms run the same root showed as a 28.8 s body stall. A fallback would not help today: the narinfo is already raw, so the upstream fallback asks for /nar/<narhash>.nar and gets 404 (TASK-310). Related: TASK-339 (raw URL lost on restart).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Holdings and the LAN narinfo answer do not claim a path before its provider record (and verified supply) exists
- [x] #2 A raw peer NAR request is bounded (header and body) and falls back within that bound to a source that serves the raw URL (upstream file with a narinfo Nix accepts, or a clean error Nix falls back on), never an upstream 404 on /nar/<narhash>.nar
- [x] #3 VM tournament half arm (graphviz 1 ms and 20 ms, mpv 1 ms) has no realise over 2x direct from a peer wait; the harness waits until the peer has admitted its share (or measures the in-admission case as its own arm)
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-14: branch task-353 = 7847610 (raw_fallback.rs) + WIP committed (advertise a persisted alias only after its provider record is published; vm-tournament peer_holds waits for every new path) + master merged (66b417e); cargo test -p daemon-core -p fabric-libp2p -p daemon-libp2p: 66 suites, 946 passed, 0 failed.
Quick tournament graphviz 1 ms all arms, one repeat, load 1.7->4.6 (evidence/task-353/20261214T235003Z-vm-tournament-quick-small-all on the branch), cold/warm % of direct (3207/2518 ms): none 96/123, half 82/115 (was 605/136 at TASK-352), full 59/55, frozen 113/131. Half stall gone (no raw_peer_no_headers, no raw_upstream_404, no nar_404).
Frozen arm: 8 narinfos still went out raw before the peer was suspect; the daemon served them from the upstream zstd file (raw_from_upstream 8, 7.5 MB via the daemon). substitution-aborted lines there are Nix closing after Content-Length (byte totals = closure once). Suspect timeout rose from 20 ms to 407 ms through the metadata-answer-time rule: costs frozen-peer detection, gains only a peer win -> A/B running (703df6b = RTT-only suspect, 47ce45b = metadata-time), medians of 3.

Cross-model review (GPT 6.1 Sol) of ea88aaa: NOT meeting contract. In lane: hold back the final chunk until size+sha256 over the delivered bytes verify (Content-Length framing otherwise lets hyper stop before the error frame); continuation hashed the upstream prefix instead of the peer's; no overrun guard; lzma-rs LZMA2 buffers the whole NAR (xz dropped from the fallback); periodic refresh never signs late-published aliases. Decided: unsupported/malformed upstream narinfo stays 404, not 502 - Nix falls back on 404 at once but retries 5xx with ~4.5 s backoff (TASK-352 redirect evidence), so 502 would be slower than direct. Follow-ups: cancellation (filed), trickling peer (filed), restart (TASK-339). Carbon review timed out twice (30 min, no output).

AC#3 measured on ea88aaa (medians of 3, % of direct cold/warm; evidence/task-353/ea88aaa/ on the branch): graphviz 1 ms half 75/103 (A/B run 703df6b, same code path), graphviz 20 ms half 99/102 full 99/100 frozen 89/119 none 93/111, mpv 1 ms half 82/81 full 83/86. No half realise over 2x direct. Remaining over direct: 20 ms frozen warm 119% (daemon fetched 3.0 MB itself = raw handed out before suspect) and 20 ms none warm 111% (no peer; TASK-347).

Landed 8a02934. AC#1 NOT done as written, decided instead (KISS): gating persisted aliases on a re-published provider record made a restarted lone producer drop its custom paths (e2e), and the stall it addressed is now bounded by the raw fallback (1 s, then the upstream beside the peer), so aliases are advertised at startup as before. Final tournament on 2b2a086 (graphviz 1 ms, medians of 3, % of direct c/w): none 123/90, half 102/90, full 57/53, frozen 113/98 (cold none/frozen noise vs earlier 98/89 runs on equivalent code). Cross-model review (GPT 6.1 Sol): round 1 NOT meeting contract -> fixed (56bdb9b); round 2 clean; round 3 (hedge, d611008): one warning, a second upstream attempt only when peer AND upstream both errored - accepted (same single extra attempt as the non-hedged path). Gates on the merged branch: fmt-check, clippy, cargo-test 90 suites 1252 passed 0 failed. e2e: lan-custom-private-bootstrap 38/38, lan-share-cross-host-serve 12/12, lan-share-zeroconfig 14/14 pass; libp2p-lan-custom-build fails its two restart checks identically on master and on a48e003 (pre-existing: a restarted consumer treats a peer that has not pushed holdings yet as not holding -> TASK-364).
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
A raw NAR URL the daemon hands out is now always backed: daemon-core/src/raw_fallback.rs bounds the peer (1 s headers, 1 s body idle), past the bound asks the upstream beside the peer (first verified 200 wins; an upstream miss leaves the peer its deadline), continues a stalled peer body from the upstream at the same offset, and serves the upstream's zstd/none file decompressed; every raw 200 goes through one verifier that holds back the last chunk until size and sha256 of the delivered bytes match NarHash (xz dropped: lzma-rs buffers whole NARs). Half-arm stall gone: graphviz 1 ms half was 605/136% of direct at TASK-352, now 75-102/90-103%; mpv half 82/81%. RTT-only suspect timeout kept (A/B: frozen 89/86% vs 122/107% with the metadata-time rule).
<!-- SECTION:FINAL_SUMMARY:END -->
