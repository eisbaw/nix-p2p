---
id: TASK-331
title: >-
  mDNS e2e: a lone lan-share provider cannot announce when its only peers are
  consume-only
status: Done
assignee: []
created_date: '2026-12-03T22:28:00Z'
updated_date: '2026-12-05T16:58:00Z'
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
- [x] #1 Decide: consume-only on a LAN-confined mDNS scope runs kad server mode, OR the topology gets a content-less router found via mDNS (still zero-bootstrap); record the decision
- [x] #2 libp2p-mdns-bootstrap and libp2p-mdns-scope-isolation pass and are back in E2E_FAST
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Decision (AC#1): the topology gets a content-less router found via mDNS, not kad-server leeches. A leech is defined as serving and announcing nothing; storing other peers' DHT records would break that. Same choice as 1528e6e (BOOT, isolation-bridge quorum peer). Libp2pMdnsTopology(quorum_router=True) adds a --libp2p-router --libp2p-mdns node on the provider's scope, no bootstrap; used by libp2p-mdns-bootstrap, libp2p-mdns-scope-isolation and measure-discovery-latency. Both mDNS scenarios are back in E2E_FAST. Still open as a product gap: a lone provider whose only LAN peers are consume-only cannot announce (it exits after the bounded retry). Side note: the lan-share-zeroconfig docstring's mutation (ii) assumes the leech helper C is A's quorum peer; as a kad client it is not (B, a lan-share kad server, is), so that mutation's stated outcome is unverified on daemon-libp2p.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Topology fix: Libp2pMdnsTopology(quorum_router=True) adds a content-less --libp2p-router found via mDNS as the lone provider's put-quorum peer. libp2p-mdns-bootstrap, libp2p-mdns-scope-isolation and measure-discovery-latency pass in just e2e-full (branch ci-green); the two mDNS scenarios are back in E2E_FAST. Product gap (lone provider + only consume-only LAN peers cannot announce) is unchanged and recorded in the notes.
<!-- SECTION:FINAL_SUMMARY:END -->
