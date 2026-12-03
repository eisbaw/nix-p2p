---
id: TASK-328
title: Remove leftover iroh variants from shared enums and the claim wire format
status: To Do
assignee: []
created_date: '2026-12-03T19:34:00Z'
labels:
  - refactor
  - iroh-removal
  - wire-format
dependencies: []
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
After the iroh backend is removed, peer-fabric (TransportOffer::Iroh, TransportTag::Iroh), daemon-core (KnownTransport::Iroh claim wire variant, Mechanism::IrohTransport, operator/budget iroh wording) and docs/PRD still name iroh. Deployed nodes never construct these. Removing them changes the claim wire format and golden vectors, so it is a separate decision. Resurrection SHA: 6868d31.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Decide whether to keep the inert wire variant for compatibility; record the decision
- [ ] #2 If removed: variants, match arms, golden vectors and docs updated; tests pass
<!-- AC:END -->
