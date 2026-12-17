---
id: TASK-354
title: A lone LAN provider whose only peers are consume-only cannot announce
status: Done
assignee: []
created_date: '2026-12-05T17:25:00Z'
updated_date: '2026-12-17T05:55:00Z'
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

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at 0bd29cc (merge of 3fa814f). A lone LAN provider whose only peers are consume-only (kad clients) now stays running, serves LAN holdings directly, and automatically publishes deferred seed + store provisions once a Kademlia server peer joins. Documented in docs/usage.md and pinned by daemon-libp2p/tests/lone_lan_provider.rs (2 integration tests, 10/10 stress runs passing, plus fail-closed mismatched-seed bite).
<!-- SECTION:FINAL_SUMMARY:END -->
