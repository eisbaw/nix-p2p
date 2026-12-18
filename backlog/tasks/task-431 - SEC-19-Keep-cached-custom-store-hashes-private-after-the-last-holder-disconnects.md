---
id: TASK-431
title: >-
  SEC-19 Keep cached custom store hashes private after the last holder
  disconnects
status: Done
assignee: []
created_date: '2026-12-17T22:38:00Z'
updated_date: '2026-12-18T04:27:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of b9383f8. Re-confirm against current HEAD before fixing. fabric-libp2p/src/holdings.rs retain drops the last certified custom flag while the raw NAR correlation survives. daemon-libp2p/src/main.rs consults only live holdings before daemon-core/src/raw_fallback.rs fetches upstream metadata. Related TASK-421 and TASK-378 cover mixed peers and slow live holders.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm SEC-19 against current HEAD and record the commit, reproduction steps and result. If stale or disproved, document the evidence and close without code changes.
- [x] #2 If confirmed, fix the root cause and add regression coverage. Fetch certified custom metadata, disconnect its only holder, then request the raw NAR. Assert zero origin requests on failure and after cache reopen. Preserve public fallback for proven public content.
- [x] #3 Re-confirm SEC-19 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Probe a previously issued private URL without correlation. Require no upstream request or redirect. Preserve legitimate public cold fallback.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reconfirmed at HEAD 2a51d95 in GitLab pipeline 1336. Run libp2p-lan-custom-build. The direct cached URL probe disclosed a request to the upstream in job 20582.

SEC-19 review at 99f5d25. Keep LAN-only raw URLs private after all correlation disappears. server.rs uses an unrestricted UpstreamPath on a double cache miss. Nix can retain the private URL after daemon restart with disk cache disabled.

Reconfirmed at HEAD 2dc3602 before fixing. GitLab 1353 job 22417. A private URL with no correlation returned HTTP 302 Found.

GitLab pipeline 1356 passed all 114 scheduled jobs on 2491e75, including cargo-test 22768. Newly issued private URLs passed double-miss HTTP and both LAN integration scenarios including no disk cache. Legacy unmarked private URLs require a client metadata refresh.
<!-- SECTION:NOTES:END -->
