---
id: TASK-225
title: Daemon narinfo-body idle timeout (fetch_buffered stall gap)
status: Done
assignee: []
created_date: 2026-08-15 21:23
updated_date: '2026-12-15T00:32:00Z'
labels:
  - performance
  - review-2026-12
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
TASK-25 added a per-read body-idle timeout to UpstreamHttp::fetch_streaming (the NAR/passthrough path). The narinfo path (UpstreamHttp::fetch_buffered -> Limited::new(..).collect()) has the SAME gap: an upstream that sends narinfo headers then stalls the (small) body indefinitely would hang collect() with nothing bounding it (connect_timeout/header_timeout only bound connect+header arrival). Wrap the buffered read in the same body-idle bound (or a total read deadline) so a stalled narinfo body fails fast at the daemon boundary too. Lower severity than the NAR path (narinfo is ~1KB, capped at MAX_NARINFO_BYTES) but still an S2 no-hang gap.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 A mock upstream that sends narinfo headers then stalls the body yields a bounded error (not a hang), proven by a biting test
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-14 multi-model review re-confirmed this at a48e003 (Kimi 3.1 P1, DeepSeek V4 Pro). Raised to high: an upstream stalling after narinfo headers hangs the request forever; plain Nix would hit its own stalled-download timeout, so this is a case where nix-p2p is slower than not using it. Wrap collect() in an absolute deadline from the request budget; tests: headers-then-silence and slow drip.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
fetch_buffered wraps the whole narinfo body collect() in body_idle_timeout (30 s default): a stalled or dripping narinfo body fails with 'not complete within' instead of hanging (merge b99f6d6, commit 8c40879). Tests a_narinfo_body_that_stalls_after_headers_fails_within_the_bound and a_narinfo_body_dripping_slower_than_the_bound_fails_too; both FAIL with the deadline set to 1 h (mutant run: 0 passed, 2 failed). Gates on the branch: just fmt-check, just clippy, just cargo-test 90 suites 1229 passed 0 failed.
<!-- SECTION:FINAL_SUMMARY:END -->
