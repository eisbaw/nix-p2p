---
id: TASK-424
title: SEC-14 Apply default privacy redaction to daemon logs
status: Done
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-18T11:23:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. Compare daemon-core/src/operator.rs PrivacyPolicy with server.rs substitution logging and daemon-libp2p/src/lib.rs announcement failures. Related TASK-120 and TASK-240.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [x] #2 If confirmed, address the root cause. Capture stdout and stderr for successful and failed operations. Verify default logs hide sensitive identifiers and explicit diagnostics retain their warning.
- [x] #3 Re-confirm SEC-61 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #4 If confirmed, fix with a failing regression first. Enable the disk cache in a disposable process and exercise malformed upstream metadata and cache corruption. Verify default logs omit hashes and retain useful errors.
- [x] #5 Re-confirm SEC-66 on current HEAD before fixes. Record the SHA, reproduction and result. If stale, close or update with evidence.
- [x] #6 If confirmed, fix with a failing regression first. Test periodic output with a peer sample both with and without diagnostics. Keep distinct estimation keys and safe upstream labels.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reproduced against 6f34981 before remediation. Default success and abort logs exposed the NAR hash. The capture test now passes. Review remaining startup and diagnostic output before closure.

SEC-61 review at fe0571e. Redact identifiers in disk cache diagnostics. Uncacheable HTTP 200 responses and per-entry cache errors print store hashes or filenames to stderr even without diagnostics. Earlier coverage disabled disk caching.

Reconfirmed at HEAD ec570ff before fixing. Disk cache stderr includes store_hash and full .nic paths. MR !25 exercises uncacheable metadata, corrupt files and read failure.

SEC-66 review at 5edd9d3. Redact periodic transfer source identifiers by default. run.rs prints full node identity keys from transfer stats every thirty seconds even with diagnostics disabled.

Reconfirmed at HEAD 6883336 before fixing. The periodic formatter prints full peer stats keys regardless of diagnostics. MR !28 probes both settings with randomized identities.

GitLab pipeline 1402 at c801f07 passed all 115 scheduled jobs including cargo-test 28130, listeners 28131 and routing VM 28214. Regression reproduced in 27361 and 27485. Listener, cache corruption and periodic transfer diagnostics tests passed for redacted defaults and explicit diagnostics.
<!-- SECTION:NOTES:END -->
