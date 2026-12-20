---
id: TASK-541
title: Model nix-p2p trust boundaries and disclosures with Threagile in GitLab CI
status: To Do
assignee: []
created_date: '2026-12-20T06:27:00Z'
labels:
  - security
  - gitlab-ci
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Re-confirm the gap on current HEAD before implementation. Track data assets, trust zones, assumptions, retention and permitted disclosures in a versioned YAML model. Include Nix clients, daemon, store, LAN signers, peers, origin, DHT, relays and logs. Use a reproducible Nix/Just command and verify on GitLab. Record runtime and retain sanitized failure evidence.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Separate confidentiality from integrity. Model the upstream hash lookup, authoritative 404, signer authority and public publication as distinct decisions.
- [ ] #2 Generate reviewed diagrams and risk changes on merge requests and keep sensitive details out of artifacts.
- [ ] #3 Exercise invalid model and unauthorized disclosure fixtures. Document custom policy checks needed beyond built-in rules.
<!-- AC:END -->
