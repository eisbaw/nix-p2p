---
id: TASK-402
title: >-
  Raw-fallback meter measures decoded bytes but the predictor divides compressed
  FileSize by it
status: To Do
assignee: []
created_date: '2026-12-16T12:11:00Z'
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
