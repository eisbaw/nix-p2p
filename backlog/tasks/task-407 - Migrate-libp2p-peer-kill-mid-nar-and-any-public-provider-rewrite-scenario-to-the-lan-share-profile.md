---
id: TASK-407
title: >-
  Migrate libp2p-peer-kill-mid-nar (and any public-provider rewrite scenario) to
  the lan-share profile
status: Done
assignee: []
created_date: '2026-12-16T20:49:00Z'
updated_date: '2026-12-20T09:36:00Z'
labels:
  - e2e
  - lan-share
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
The 2026-12-16 raw-serve pin (rewrite requires PUSHED holdings; a kad record alone never rewrites - it cost the lan-overhead unreachable arm 5.7s vs 0.7s) reddened the e2e libp2p-peer-kill-mid-nar positive oracle at HEAD (16-17/19, upstream.nar=1 in the fault-off arm): the scenario's A is a PUBLIC --libp2p-provide-store provider (no --profile lan-share), so A never runs the holdings exchange and B never sees a pushed set naming big - the rewrite never fires (verified: B serves the un-rewritten narinfo after 60s of polling; readiness observable is the URL rewrite, NOT Compression - big is uncompressed upstream). The scenario predates lan-share and assumed the kad-record rewrite. MIGRATION: A and B run --profile lan-share (A then pushes via the 364 key-less StoreBackedHoldings publisher; B receives), keeping the explicit --libp2p-bootstrap to BOOT (lan_isolation_or_refuse admits a direct-LAN-IP bootstrap; pod IPs qualify). Open questions scoped: (a) scope interop between the lan-share frozen scope and BOOT's public scope for kad; (b) the no-injection oracle wording (discovery still via kad through boot?); (c) sweep ALL scenarios for the same shape (the stall scenario's provider has the same gap). The push-aware readiness mechanism (poll the narinfo until the URL differs from the fixture token) is landed and reusable. Note: master CI is red on this one scenario until migrated - a deliberate product-semantics change (kad records are unverified claims), not a daemon defect; the lab gate passes with the pin. Also: the raw-NAR hedge floor was returned to 1s (the 250ms RTT-derived floor raced the store-dump spawn leg ~300-600ms to first byte and would waste upstream egress in the lan-share shape - caught before merge, pinned by the flipped unit test).
<!-- SECTION:DESCRIPTION:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reopened on 023e590c. Pipeline 1616 job 38015 failed 16/18 with upstream.nar=1 in the positive control. The kill fired and integrity passed. This is the original observable symptom. Re-confirm on current HEAD before edits and capture sanitized consumer timing and provider state to distinguish a hedge from an unavailable peer. No evidence yet that the original cause recurred. Preserve zero positive-control egress and the kill-arm delta.

Reproduced on retry 38297 and job 38303 (one failure among six parallel replicas). The consumer discovered the peer but hit the 4.437 s header hedge. Schedule both 110 MiB controls serially after other CI work. Keep production thresholds and the zero-egress and kill assertions unchanged. Other projects may still load the runner.

Reconfirmed on 023e590c and isolated a 4.437 s production header hedge under parallel load in job 38303. Commit 61db2da8 schedules both large store controls after parallel jobs with one shared resource group. Jobs 38425 and 38426 passed in pipeline 1625, then 38672 and 38673 passed on master in 1627. Assertions and runtime behavior are unchanged. Other projects can still load the runner.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Fixed at 57fb9b3. Root-cause correction: the failure on libp2p-peer-kill-mid-nar (and libp2p-peer-stall-mid-body) was NOT a missing lan-share rewrite (big is already uncompressed upstream) - consumer logs showed 'peer sent no NAR headers within 1s; asking the upstream too'. A live store-dump serve of the 110 MiB big fixture takes >1s in nix-store --dump + BLAKE3 pass-1 before writing /nar/4 headers, so the fixed 1s header hedge raced pass-1 and lost to the loopback upstream. Fixes: (1) BoundedRawPeer::headers_bound adds a size-scaled pass-1 grace (nar_size / 32 MiB/s, hard-capped at 5s; negligible ~30ms for 1 MiB, ~4.4s for 110 MiB; down/frozen holders still hedge at t=0 via usable_holders); unit-tested; (2) fabric-libp2p::known_holders no longer lets an un-pushed peer (router) erase a positive holder (Some(true)); (3) removed the broken readiness check from peer-kill and updated stall-mid-body's mid-body marker assertions to recognize BoundedRawPeer's 1s mid-body continuation ('peer NAR body stopped after'). Verified: libp2p-peer-kill-mid-nar PASS (18/18, 29.9s), libp2p-peer-stall-mid-body PASS (19/19, 34.4s), full workspace gates PASS (92 suites, 1354 passed, 0 failed), lan-overhead gate PASS (all 4 arms).
<!-- SECTION:FINAL_SUMMARY:END -->
