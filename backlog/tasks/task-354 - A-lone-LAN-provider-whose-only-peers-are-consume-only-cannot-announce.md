---
id: TASK-354
title: A lone LAN provider whose only peers are consume-only cannot announce
status: To Do
assignee: []
created_date: '2026-12-05T17:25:00Z'
labels:
  - lan-share
  - mdns
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Split out of TASK-331. daemon-libp2p runs --libp2p-leech (consume-only) as a kad CLIENT, so on a LAN with one provider and only consume-only peers the provider's put fails ('the quorum failed; needed 1 peers') and, after its bounded in-daemon retry, the provider exits. Deployed hosts are lan-share (kad servers), so production is unaffected today, but a zero-config LAN of one provider plus consume-only laptops hits it. The e2e mDNS topology now adds a content-less router (TASK-331) and so no longer exercises this case. Options: keep the provider running and retry until a kad server appears, run consume-only as a kad server on LAN-confined scopes (conflicts with the leech 'serves nothing' definition), or document the requirement.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Decide and record the intended behaviour for a lone provider with only consume-only LAN peers
- [ ] #2 An e2e or integration test pins the chosen behaviour
<!-- AC:END -->
