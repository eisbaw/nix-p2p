---
id: TASK-403
title: Raw-fallback continuation aborts Nix for xz-compressed upstream NARs
status: Done
assignee: []
created_date: '2026-12-16T12:11:00Z'
updated_date: '2026-12-16T13:24:00Z'
labels:
  - never-slower
  - bug
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Panel (Kimi K3.1 Pro, GPT 6.2 Astra, Gemini 4 Carbon) 2026-12-16, verified by reading: Kimi P1. daemon-core/src/raw_fallback.rs:141-145 accepts only none/zstd; cache.nixos.org serves a large fraction as .nar.xz. A peer freezing mid-body on an xz path: before headers, 1 s stall then 404 (>1 s slower than direct); mid-body, continued() aborts Nix's HTTP stream with an error (xz -> NoUpstreamFile::Unsupported). Fix: streaming xz decode (xz2/liblzma, bounded dictionary window - NOT lzma-rs which buffers whole NARs; that was why xz was dropped) + RTT-derived headers bound.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 A peer freeze mid-body on an xz-served NAR continues from the upstream at the byte offset; no abort, no 404
- [ ] #2 A bounded-memory streaming xz decode (state the dictionary bound)
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at f5d9c1b (commit c770116). xz2 (liblzma binding; lzma-rs NOT reintroduced) streams xz via XzDecoder::new_stream with XZ_MEMLIMIT=128 MiB (liblzma refuses clean; xz -9's 64 MiB dictionary fits) and decoded bytes capped at NarSize - the whole decode bound is 128 MiB regardless of file headers. upstream_file accepts Compression: xz; a peer freeze mid-body on an xz path continues at the byte offset (was: abort). Bite: both new tests fail with the xz arm removed (404 / abort).
<!-- SECTION:FINAL_SUMMARY:END -->
