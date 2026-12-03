---
id: TASK-315
title: >-
  Accept loop logs 'concurrent-serve ceiling full' when no serve gate is
  installed
status: Done
assignee: []
created_date: '2026-12-03T19:12:00Z'
updated_date: '2026-12-03T19:23:00Z'
labels:
  - hardening
  - observability
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
fabric-libp2p/src/swarm.rs:3278-3284: ServeGate::admit_accepted_stream returns StreamAdmission::Decline for BOTH a missing gate (HIGH#1 fail-closed) and a full count ceiling, and the accept loop always logs WARN 'concurrent-serve ceiling full'. On never-serving nodes (consume-only, leech, mdns-only) that is false, and any peer opening /nar streams can flood the log (one WARN per stream). Source: 2026-12-03 multi-model review (gpt/argon/opus) of uncommitted TASK-303 follow-up changes on top of 9bf30c8. (all 3 reviewers, verified).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 StreamAdmission::Decline carries its cause (no gate vs ceiling full) and the log names the actual cause
- [x] #2 The no-gate decline is logged at debug or rate-limited so a remote peer cannot flood WARN logs
- [x] #3 A test covers both decline causes
<!-- AC:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
StreamAdmission::Decline now carries DeclineCause {NoServeGate, CeilingFull}. The accept loop logs CeilingFull at warn and NoServeGate at debug (a remote peer can no longer flood WARN). Test: swarm::tests::decline_names_missing_gate_and_full_ceiling_distinctly.
<!-- SECTION:FINAL_SUMMARY:END -->
