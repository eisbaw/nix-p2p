---
id: TASK-402
title: >-
  Raw-fallback meter measures decoded bytes but the predictor divides compressed
  FileSize by it
status: Done
assignee: []
created_date: '2026-12-16T12:11:00Z'
updated_date: '2026-12-16T13:24:00Z'
labels:
  - performance
  - bug
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Panel (Kimi K3.1 Pro, GPT 6.2 Astra, Gemini 4 Carbon) 2026-12-16, verified by reading: Astra P1. The outer FallbackNarSource meters its secondary's OUTPUT body; the raw secondary (UpstreamRawNar) has already decoded the compressed file, so a real fallback records RAW bytes/s where the predictor (peer_known_slower / estimated_wire_bytes) expects WIRE bytes/s - corrupting the upstream estimate by ~3x (the compression ratio). Also daemon-core/src/peer_source.rs:352-364 sorts unsampled providers as 0 ms, ahead of measured ones.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 The upstream estimate records the compressed HTTP file body rate (meter before decode, once)
- [ ] #2 Provider ordering does not rank unmeasured providers ahead of measured ones
- [ ] #3 Test: a known compressed/raw size ratio, raw size above and wire size below the bulk threshold
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at f5d9c1b (commit b5fbe57). UpstreamRawNar meters the compressed HTTP file body once, before decode (injectable TransferStats, .with_stats test seam); the outer FallbackNarSource no longer double-meters raw-key responses (decoded bytes were corrupting the upstream estimate by the compression ratio). Unmeasured providers now sort LAST (unwrap_or(u64::MAX)), not as 0 ms ahead of measured ones. Bite: the_upstream_estimate_is_fed_in_wire_bytes_per_second (raw 600 KB > bulk threshold vs wire 25 KB <, old code Some(31 MB/s)); a_measured_provider_is_tried_before_an_unmeasured_one (reverted sort: unmeasured served first).
<!-- SECTION:FINAL_SUMMARY:END -->
