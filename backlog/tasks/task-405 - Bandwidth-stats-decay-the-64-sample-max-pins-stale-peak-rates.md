---
id: TASK-405
title: 'Bandwidth stats decay: the 64-sample max pins stale peak rates'
status: Done
assignee: []
created_date: '2026-12-16T12:11:00Z'
updated_date: '2026-12-17T04:29:00Z'
labels:
  - performance
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Panel (Kimi) 2026-12-16: transfer_stats.rs:387-391 takes .max() over 64 bulk samples - a link degraded from 100 MB/s to 2 MB/s stays rated 100 MB/s for 63 transfers. Also the cold estimated_wire_bytes default is 1.0x where the zstd/xz prior is ~1/3x.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Aged/decayed bandwidth with a test: degrade the link, assert the estimate follows within N samples
- [ ] #2 Cold compression-ratio prior from the codec family until upstream narinfos are observed
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at 6cc0793 (merge of d7f94d9). Replaced 64-sample .max() in peer-fabric/src/transfer_stats.rs with integer-only 5/8-per-sample decayed bulk peak (100 MB/s -> 2 MB/s drops to <=2.5 MB/s within 8 samples and exact 2 MB/s at sample 9 instead of staying pinned for 63 transfers) and added CodecFamily cold wire-bytes prior (Compressed 1/3, Raw 1/1) until real upstream narinfo ratios are observed. Updated docs/lan-holdings.md. Bite-proven by degraded_link_bulk_bandwidth_decays_within_n_samples and cold_compression_ratio_prior_uses_codec_family_until_observed; zero floats (check-no-floats clean).
<!-- SECTION:FINAL_SUMMARY:END -->
