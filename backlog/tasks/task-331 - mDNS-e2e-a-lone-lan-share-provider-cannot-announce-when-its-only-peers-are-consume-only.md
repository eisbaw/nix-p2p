---
id: TASK-331
title: >-
  mDNS e2e: a lone lan-share provider cannot announce when its only peers are
  consume-only
status: To Do
assignee: []
created_date: '2026-12-03T22:28:00Z'
labels:
  - e2e
  - lan-share
  - mdns
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
After TASK-327, libp2p-mdns-bootstrap and libp2p-mdns-scope-isolation fail (both taken out of E2E_FAST): the mDNS topology's consumers run daemon-libp2p --libp2p-leech, a consume-only kad CLIENT, so the lone provider's put fails ('the quorum failed; needed 1 peers') and it exits. The composite daemon ran those leeches as kad servers. Production is unaffected (deployed hosts are lan-share = kad servers), but a zero-config LAN with one provider and only consume-only laptops would hit the same thing. Related: TASK-330 (topology re-port). BOOT and the isolation-bridge quorum peer were fixed by running them with --libp2p-router (commit 1528e6e).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Decide: consume-only on a LAN-confined mDNS scope runs kad server mode, OR the topology gets a content-less router found via mDNS (still zero-bootstrap); record the decision
- [ ] #2 libp2p-mdns-bootstrap and libp2p-mdns-scope-isolation pass and are back in E2E_FAST
<!-- AC:END -->
