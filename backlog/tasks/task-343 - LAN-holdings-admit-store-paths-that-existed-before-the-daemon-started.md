---
id: TASK-343
title: 'LAN holdings: admit store paths that existed before the daemon started'
status: In Progress
assignee: []
created_date: '2026-12-04T18:12:00Z'
updated_date: '2026-12-21T14:28:00Z'
labels:
  - lan-share
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
TASK-335: paths present in /nix/store before the daemon started are admitted to the servable index (signed, verified) only on their first LAN request; only paths that appear later are admitted in the background. So after a restart a peer lists few of its paths, and the first request per path pays the slow produce (~100 ms+, which loses to upstream). Admit existing valid paths in the background at startup, rate-limited (peer CPU measured at ~235 ms per path for verification on texlive), most useful first.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 After a daemon restart, existing valid store paths become listed in holdings without a LAN request, within a documented time
- [ ] #2 Startup admission is rate-limited and its CPU cost measured
- [ ] #3 Test: a path present before start is listed after start
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Reopened on 4495ff1c. Reconfirm current HEAD before fixing. GitLab 42494 and 42515 reproduce zero peer serves for the full keyless store with direct downloads or after restart. Extend shared admission without creating signing authority.
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed at 89fb0cf (merge of 3d7d26a). Added rate-limited, newest-mtime-first background startup admission (StartupAdmissionPace::DEFAULT: concurrency=1 keeping >=1 work permit free for live requests, yields to fresh builds, stops at path_limit without evicting persisted/new paths, aborts cleanly on drop; inter-path delay max(100ms, 3*verify_elapsed) capping CPU duty cycle <=25% of one core, ~9.5 paths/s typical / ~1.06 paths/s on 235ms heavy paths). Bite-proven by preexisting_store_paths_are_admitted_in_background_newest_first_without_lan_request and startup_admission_stops_at_path_limit_and_aborts_cleanly_on_drop.
<!-- SECTION:FINAL_SUMMARY:END -->
