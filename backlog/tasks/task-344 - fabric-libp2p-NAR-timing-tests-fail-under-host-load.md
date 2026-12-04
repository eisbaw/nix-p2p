---
id: TASK-344
title: fabric-libp2p NAR timing tests fail under host load
status: In Progress
assignee: []
created_date: '2026-12-04T18:12:00Z'
updated_date: '2026-12-04T18:12:00Z'
labels:
  - tests
  - flaky
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Observed during TASK-335 at host load 20-28: fabric-libp2p nar::tests::clean_fin_wins_simultaneous_request_half_close_and_records_success and nar::tests::process_mid_body_transport_failure_unwinds_before_the_serve_deadline fail even when run alone; daemon-libp2p --test multi_relay_hints (production_signed_hint_resolves_unknown_r2_and_is_load_bearing) and proc-supervisor --lib also failed in that run. They pass at load 4-13. Make them deterministic (paused tokio time, event-driven waits) without weakening what they assert.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 The listed tests pass with the host loaded (e.g. stress-ng or a parallel cargo build) in 10 consecutive runs
- [ ] #2 No assertion weakened; each fix explains the race it removes
<!-- AC:END -->
