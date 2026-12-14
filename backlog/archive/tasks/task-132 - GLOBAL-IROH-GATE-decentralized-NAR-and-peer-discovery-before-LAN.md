---
id: TASK-132
title: GLOBAL-IROH GATE decentralized NAR and peer discovery before LAN
status: To Do
assignee: []
created_date: 2026-08-11 05:31
updated_date: '2026-12-14T23:43:00Z'
labels:
  - iroh
  - discovery
  - dht
  - decentralized
  - global
  - journey
  - e2e
  - blocking
  - wave-2c
  - deferred-pending-202
dependencies:
  - TASK-83
  - TASK-89
  - TASK-103
  - TASK-115
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Prove the mandatory global Iroh journey before LAN using decentralized content discovery. Validate decentralized-content-discovery-v1 and public-node-discovery-v1 then start from cold empty run-unique state: resolve one asked NAR identity to provider NodeIds through TASK-103 with tracker and LAN disabled resolve a returned NodeId through TASK-89 connect over Iroh and complete a real-Nix transfer. No central tracker or single discovery service may be required. Failure blocks production and LAN admission.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Validate passing decentralized-content-discovery-v1 and public-node-discovery-v1 schemas tree evidence hashes and mutations. Unsupported tracker-backed stale missing or fabricated inputs fail closed.
- [ ] #2 A cold two-daemon real-Nix build resolves the asked NAR through TASK-103 then its provider NodeId through TASK-89 and transfers exactly NarSize decoded bytes over Iroh with zero upstream NAR-body egress.
- [ ] #3 An identical cold peers-disabled control succeeds with positive upstream NAR-body egress and narinfo probe control QUIC wire and decoded payload bytes remain separately attributed.
- [ ] #4 Tracker LAN named candidate peer address content locator prior rendezvous and harness DHT insertion are disabled and packet or source mutations prove each guard.
- [ ] #5 At least three independent DHT routing or bootstrap nodes start with run-unique state. Loss of any one partition rejoin provider withdrawal expiry and persistent-provider restart have bounded typed outcomes without a central dependency.
- [ ] #6 Content lookup address resolution dialing and transfer have distinct spans sources deadlines and outcomes. MISS cannot hide dependency failure undiallable providers or transfer failure.
- [ ] #7 Clocks start before services and daemons. Content lookup is bounded by 15000 ms address lookup by 10000 ms outage-to-upstream fallback by 16000 ms and cold startup-to-resolved dialable offer by 30000 ms with at most 1000 ms scheduler grace.
- [ ] #8 Emit global-iroh-journey-v1 verdict=pass bound to manifests bytes timings packets inputs and mutations. Only decentralized pass is eligible for review and no result selects a production default or claims public-Internet NAT proof.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Mandatory decentralized qualification gate. TASK-101 tracker artifacts may be attached later only as comparison data and are neither dependencies nor valid substitutes.

TASK-162 (64d0779) landed the production libp2p CONSUMER config path (build_libp2p_nar_source from Libp2pSourceConfig; CLI --libp2p-bootstrap/-provider-addr/-listen/-scope/-identity-seed), proven by an in-process integration test through the real serving stack (discover via kad NOT injected -> fetch -> gate-1 BLAKE3 -> serve byte-identical). This is the consumer half of the cold decentralized journey. Still injected per TASK-159: provider byte-transfer dial address (node_locator() is None) - the DISCOVERY is decentralized, the DIAL is out-of-band. A libp2p SERVING daemon from the real catalog is not yet CLI-exposed (TASK-146).

COMPASS backlog surgery 2026-08-13 (F3): DEFERRED-STACK. Per PRD Wave-2c the PRODUCTION stack is libp2p-PRIMARY (iroh OPTIONAL). The production-qualifying DECENTRALIZED-DISCOVERY gate is therefore the LIBP2P one — already proven by the landed routed-separate-netns e2e (TASK-179) + the multi-daemon container journey (TASK-161), both Done. This task certifies the OPTIONAL iroh global-discovery path (the tournament arm), so it must NOT consume primary-cornerstone budget: lowered to Medium and marked deferred-stack. Revisit only when the iroh transport tournament is actually run (needs the budget-freeze + evidence forge-resistance TASK-187).

COHERENCE REFRAME 2026-08-14 (COMPASS flag 2 / TASK-202): this is an IROH-framed task. Under the PRD Wave-2c authority (libp2p-PRIMARY) and the now-PROVEN libp2p-kad decentralized discovery (TASK-103 MVP Done + TASK-159 resolution + TASK-179 routed netns), the PRODUCTION decentralized-discovery gate is the LIBP2P path (TASK-103 -> 191 -> 194, all Done), NOT iroh. So this task is OPTIONAL-TRANSPORT REFERENCE (an iroh comparison arm), not the production gate its title/framing implies. OWNER DECISION (COMPASS fork point, not mine to make): whether iroh remains a FUNDED transport/tournament arm at all determines this task's priority — if iroh is deprioritized under libp2p-primary, demote accordingly. Left priority unchanged pending that product call. The PRD execution-order prose (§693-734, 'GLOBAL-IROH GATE') still reads as iroh-first and needs owner-reviewed reconciliation to Wave-2c (that PRD-prose edit is TASK-202, owner-review-gated).

Deprioritized to Low in the Wave-2c cleanup (2026-08-14): libp2p-PRIMARY trunk proven (libp2p-kad discovery + store-supply + streamed NAR). Per PRD §634-691 (normative owner-direction authority) content discovery is libp2p-kad; iroh is an OPTIONAL transport only. This task belongs to a superseded-discovery / premature-tournament / far-future-BitTorrent / optional-comparator track. Fate confirmed by TASK-202 (owner-gated §693-743 reconcile). Reversible — not deleted; revisit after 202.

2026-12-14 backlog refinement: obsolete. The iroh backend was removed in TASK-327 (resurrect from 6868d31); this task targets only iroh (or compares against it). Current focus is LAN-share performance. Archived, not done.
<!-- SECTION:NOTES:END -->
