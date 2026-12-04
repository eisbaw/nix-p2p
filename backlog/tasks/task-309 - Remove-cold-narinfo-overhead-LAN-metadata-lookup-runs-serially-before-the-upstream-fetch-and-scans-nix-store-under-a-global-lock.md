---
id: TASK-309
title: >-
  Remove cold-narinfo overhead: LAN metadata lookup runs serially before the
  upstream fetch and scans /nix/store under a global lock
status: In Progress
assignee: []
created_date: 2026-10-07 05:17
updated_date: '2026-12-04T01:52:00Z'
labels:
  - performance
  - lan
  - overhead
dependencies: []
references:
  - daemon-libp2p/src/lan_metadata.rs
  - scripts/live_overhead.py
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Measured on a deployed lan-share host on 2026-10-07 with `just live-overhead narinfo` (scripts/live_overhead.py), on narinfos NOT in the daemon's disk cache. Cold narinfo p50 was 605-818 ms through the daemon, against 102-185 ms through an upstream-only control instance of the same binary in front of the same upstream relay. At concurrency 24 the daemon managed 6-12 req/s against the control's 151 req/s. A later run, with the host heavily loaded (load average 34) and tunnel RTT at 58-100 ms, gave p50 4.6 s, and p50 20.3 s at concurrency 24. This is consistent with `LAN_METADATA_TIMEOUT` (inferred, not traced; AC#1 tracing will confirm): queued lookups wait out the full 20 s cap before falling back to upstream. Nix resolves a closure level by level, so this cost multiplies: a cold php-with-extensions closure (121 paths) took 42.4 s via nix-p2p against about 11.9 s direct.

Scope: `metadata_source` (daemon-libp2p/src/main.rs) installs `LanNarinfoSource` whenever LAN trusted public keys are configured, not only with --lan-share-custom-builds. Only the local leg needs the signing key; pure LAN consumers pay the fan-out too. Only disk-cache misses pay; see TASK-314 (leaf narinfos are never disk-cached).

Verified by code reading: `LanNarinfoSource::fetch_within` runs `LanNarinfoSource::lookup` to completion before `upstream.fetch_within`.
1. Local leg, `LocalLanMetadata::produce`. It holds the global `publication` tokio Mutex and does a full `tokio::fs::read_dir` of /nix/store (143,740 entries here; 163-230 ms per scan in an rdbench that times exactly this call). If the path exists locally, it then runs `nix path-info`, signs, `LanAliases::admit` (a full NAR verify via `verify_and_register`) and announces, still under the mutex. `produce` does not distinguish custom builds from public paths: any local path is admitted until the 4096 alias budget is full. A peer that holds a requested public path therefore pays far more than a scan. Separately, the 200,000-entry scan cap makes every lookup return None, silently, once a store is larger than that.
2. Fan-out to all LAN peers. On a miss it waits for every peer to answer, and each peer runs the same `produce` under its own global lock. Unverified hypothesis: `fetch_lan_metadata` reconnects to LAN peers that are not connected via `connect_lan_metadata` with the 20 s timeout, so an asleep peer may stall every cold narinfo.

The daemon-minus-control gap also includes other serial stages the control skips: the `will_serve_raw` provider lookup in `respond_narinfo`, the disk-cache install and `public_allowlist.learn`. The split between stages above is arithmetic, not a measurement, so AC#1 adds tracing.

rdbench (scratch, not in repo): a tokio main that awaits `tokio::fs::read_dir("/nix/store")` and `next_entry()` to the end with a non-matching 33-char prefix, timed with `Instant` (3 sequential runs, then 8 and 24 concurrent).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Integer-ms tracing at each narinfo stage (disk cache, LAN metadata local leg, LAN fan-out, upstream fetch, raw-serve provider lookup, cache install), emitted per request.
- [ ] #2 On a disk-cache miss for a path that is not a LAN custom build, the LAN metadata stage adds at most 10 ms p50, measured with tracing and `just live-overhead narinfo`; no request waits LAN_METADATA_TIMEOUT because of lock queueing or an unreachable peer.
- [ ] #3 No per-request scan of the store directory. The one-publication-lifecycle-per-content-key invariant is kept via per-key exclusion instead of one global lock held across I/O. The 200,000-entry cap no longer fails silently.
- [ ] #4 Which signature a consumer receives for a public path that a peer also holds (the LAN signature or upstream) is decided and documented, because racing or reordering the lookup changes it. The libp2p-lan-custom-build and libp2p-lan-custom-private-bootstrap e2e scenarios pass, and no trust checks are weakened.
- [ ] #5 Before and after numbers are recorded in the notes: `just live-overhead narinfo` on never-requested paths (the tool keeps a ledger) and `just live-overhead realise` on a closure not previously requested.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-03 podman lan-overhead (testproxy RTT 50 ms, c16/j16, peer SIGSTOPped = unreachable). Before (86686c4^): cold narinfo p50 25135 ms, closure realise 151112 ms vs control 1077 ms. After race + 30 s peer backoff + 500 ms LAN grace (b0acdf1): cold narinfo p50 5663 ms, realise 53693 ms vs control 904 ms; healthy peer unchanged (7/33 NARs from the peer, cold p50 102 ms). The remaining ~5 s per narinfo, also on disk-cache hits (warm p50 5002 ms), is will_serve_raw's kad find_providers waiting out the 5 s discovery deadline against the frozen peer. Not yet fixed: the store scan under the global lock (AC#3) and per-stage tracing (AC#1).

2026-12-04: race became a 250 ms LAN head start (privacy: LAN-held hashes never reach upstream); peer answer cache, in-process NAR verify, lock only around admission+announce. Store scan still per uncached lookup. lan-overhead 20261204T014733Z (testproxy RTT 50 ms, 20 MiB/s; closure 33 paths, j16; realise = median of 3): direct 717 ms; control 702; full peer 251 (2.9x faster); healthy peer 541 (25% faster); unreachable (SIGSTOP) 31991.
<!-- SECTION:NOTES:END -->
