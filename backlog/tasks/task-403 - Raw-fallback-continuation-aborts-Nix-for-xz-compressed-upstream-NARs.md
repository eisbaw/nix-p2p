---
id: TASK-403
title: Raw-fallback continuation aborts Nix for xz-compressed upstream NARs
status: To Do
assignee: []
created_date: '2026-12-16T12:11:00Z'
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
