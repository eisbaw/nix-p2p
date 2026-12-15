---
id: TASK-130
title: 'Iroh LAN node discovery: address-free local connection component'
status: To Do
assignee: []
created_date: 2026-08-11 03:30
updated_date: '2026-12-14T23:43:00Z'
labels:
  - iroh
  - discovery
  - lan
  - wave-2c
  - deferred-pending-202
dependencies:
  - TASK-114
  - TASK-115
  - TASK-136
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
After TASK-132 proves, TASK-133 independently reviews, and TASK-136 admits a passing global-first Iroh milestone, add explicitly enabled LAN-local NodeId/address discovery to the shared TASK-115 runtime. This later independent component discovers candidates and establishes a real Iroh connection within a local network without peer-address, claim or content-locator injection. It publishes no content inventory and contacts no DNS/pkarr, relay, Mainline, tracker or other public infrastructure. Full zero-content-injection LAN Nix substitution remains owned by TASK-100 plus TASK-116, which consume these recorded LAN candidates.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Offline-test remains the default and is network-silent. LAN discovery is opt-in and packet-capture evidence shows only the declared LAN-local multicast/direct traffic: no DNS/pkarr, n0 relay, Mainline, tracker or public bootstrap contact.
- [ ] #2 The mechanism documents and reports exactly which NodeId/address/service fields it advertises, recipients, TTL and withdrawal behavior. It advertises no NarHash, StorePath, closure membership or content inventory.
- [ ] #3 Startup, duplicate announcements, stale withdrawal, malformed/spoofed records, interface churn and restart are bounded by named deadlines; failures remain typed node-discovery unavailable outcomes and never become content MISS or bypass Iroh identity checks.
- [ ] #4 The evidence is explicitly component-level, records discovery source and confirmed network path, and cannot be labelled a zero-injection Nix build. TASK-116 must use TASK-130 LAN candidates with public discovery disabled to prove that full vertical slice.
- [ ] #5 Two daemon runtimes in separate network namespaces on the same LAN discover both stable NodeIds and dialable addresses through the explicitly enabled local mechanism, then establish a real bidirectional Iroh connection with no peer address, claim or content locator supplied by the harness.
- [ ] #6 The task cannot start without a valid global-iroh-pass-v1 artifact from TASK-136 matching the current tree and TASK-133 verdict. Dependency and source guards reject mere predecessor completion, no_go, stale/fabricated tokens, tracker-only partial evidence, or waived review.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Global-first graph revision 2026-08-11: LAN discovery is intentionally sequenced after the TASK-132 global journey, TASK-133 independent review/verdict, and TASK-136 pass-only admission/re-plan gate. It remains a required independent deployment mechanism, but no longer bootstraps or blocks the first global peer/content discovery slice. A whole-global no_go leaves TASK-136 incomplete and this task blocked.

Deprioritized to Low in the Wave-2c cleanup (2026-08-14): libp2p-PRIMARY trunk proven (libp2p-kad discovery + store-supply + streamed NAR). Per PRD §634-691 (normative owner-direction authority) content discovery is libp2p-kad; iroh is an OPTIONAL transport only. This task belongs to a superseded-discovery / premature-tournament / far-future-BitTorrent / optional-comparator track. Fate confirmed by TASK-202 (owner-gated §693-743 reconcile). Reversible — not deleted; revisit after 202.

2026-12-14 backlog refinement: obsolete. The iroh backend was removed in TASK-327 (resurrect from 6868d31); this task targets only iroh (or compares against it). Current focus is LAN-share performance. Archived, not done.
<!-- SECTION:NOTES:END -->
