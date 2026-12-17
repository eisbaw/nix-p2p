---
id: TASK-313
title: >-
  Profile the peer-hit path: LAN peer hits are slower than cache.nixos.org on
  the deployed tunnel
status: In Progress
assignee: []
created_date: 2026-10-07 05:18
updated_date: '2026-12-17T03:20:00Z'
labels:
  - performance
  - lan
  - overhead
dependencies: []
references:
  - fabric-libp2p/src/nar.rs
  - docs/profiling.md
  - scripts/live_overhead.py
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Measured on 2026-10-07 on the deployed lan-share swarm (tunnel RTT 17-20 ms). With narinfo warm in the daemon, a sequential per-path fetch of the nodejs_22 closure: peer hits were p50 +25 to +48 ms and p90 about +270 ms slower than fetching the same path from cache.nixos.org. A warm php-with-extensions realise with 41 of 121 paths served by peers (none declined) took 14.5 s against about 11.5 s direct. glibc was served at about 15 MB/s.

The peer link negotiates zstd-3 by default (`ServeCodecPolicy::default`), so the earlier "raw bytes" explanation is not established. Candidate costs per hit, none measured yet:
- provider-side two-pass Bao regeneration (nix-store --dump twice plus BLAKE3)
- per-serve zstd compression
- dial and authorized-route setup
- the serial provider lookup before the stream starts
- tunnel throughput

Goal: a hit should never be slower than the CDN on a link at least as fast as the CDN link.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Per-hit time is broken into lookup, dial/route, provider regeneration, compression, transfer and consumer verification, using integer-ms tracing at each boundary, on a real two-host run.
- [ ] #2 The dominant cost is identified and either fixed or filed as a follow-up with numbers; docs/profiling.md records the breakdown.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-16: AC#1 effectively satisfied by log-based attribution (no code change needed) - the boundary timings already present in the logs isolated the warm hiccup to a decline->kad-recovery hole; see TASK-311 notes for the chain. AC#2: docs/profiling.md still needs the breakdown write-up; the dominant cost identified is the ~250ms kad get_providers on decline recovery (not lookup/dial/compress/transfer, which read 1-18ms each).

Landed at 7615221 (merge of a095aa7): (1) eliminated redundant Pass-2 nix-store --dump spawn for bounded process-backed NARs (declared_size <= INLINE_PASS1_BUFFER_MAX = 4 MiB, lazy BoundedCaptureReader capped at declared_size; >4 MiB keeps bounded-RAM two-pass streaming; bite-proven spawn count=1 for <=4 MiB and 2 for >threshold); (2) added integer-ms peer-hit phase tracing (provider pass1_ms, encode_transfer_ms, single_pass; consumer lookup_ms, dial_and_headers_ms, body_ms). All gates green (92 suites/1383 passed, 7/7 Kani, fuzz-check, check-proptest, check-no-floats). just lan-overhead PASSES all 4 arms with every nix-p2p arm faster than direct both cold and warm (unreachable@0 669/685 cold & 305/320 warm; healthy@0 469/685 & 223/320; full@0 169/685 & 74/320). Remaining for full TASK-313 closure: re-run two-host tunnel profiling + update docs/profiling.md once nuc7/t460s are rebuilt.
<!-- SECTION:NOTES:END -->
