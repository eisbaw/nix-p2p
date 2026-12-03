---
id: TASK-333
title: 'Take kad off the lan-share narinfo path: will_serve_raw from a local LAN index'
status: To Do
assignee: []
created_date: '2026-12-03T22:44:00Z'
labels:
  - performance
  - lan-share
dependencies:
  - TASK-332
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
will_serve_raw runs a kad find_providers walk before every narinfo response, including disk-cache hits; with a frozen LAN peer it waits out the 5 s discovery deadline (warm p50 5002 ms, TASK-309 notes). For lan-share, answer the raw-serve decision from a local in-memory index of which known LAN peers hold a NarHash (fed by LAN announcements / the holdings exchange), with no network round trip on the narinfo path. Public-share kad behaviour is unchanged.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 On lan-share, will_serve_raw makes no kad query and adds < 1 ms p50
- [ ] #2 Unreachable-peer arm: narinfo p50 within the gate margin of direct
- [ ] #3 Healthy-peer arm still gets peer-served NARs
<!-- AC:END -->
