---
id: TASK-430
title: >-
  Investigate missing announce-after-fetch for a 110 MiB NAR on a seeded
  provider
status: To Do
assignee: []
created_date: '2026-12-17T20:26:00Z'
labels:
  - e2e
  - libp2p
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
An exploratory S10 variant at 641980f requested the 110 MiB raw big fixture on a provider already seeding lib. In GitLab jobs 19534 and 19649 the provider did not report publication and the consumer fetched from upstream. The original signed app closure is a separate regression. Re-confirm on current HEAD before fixing, capture publication events rather than the tail of periodic stats, and distinguish materialisation, verification and announcement errors.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Re-confirm on current HEAD with an independent large raw growth scenario
- [ ] #2 Show verified peer delivery with zero upstream NAR requests or document a deliberate resource limit with evidence
<!-- AC:END -->
