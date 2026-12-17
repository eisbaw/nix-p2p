---
id: TASK-426
title: SEC-16 Prevent local takeover of NixOS substituter and relay ports
status: Done
assignee: []
created_date: '2026-12-17T13:42:00Z'
updated_date: '2026-12-17T21:34:00Z'
labels:
  - security
  - security-review
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Static review of 6f34981. Re-confirm against current HEAD before fixing. nixos/nix-p2p.nix configures preferred localhost HTTP listeners. Check whether an unprivileged user can bind the ports during daemon or relay downtime and observe store hashes. Signature enforcement remains relevant.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Before any fix, re-confirm this finding against current HEAD and record the commit and reproduction evidence. If stale or disproved, close with evidence without changing code.
- [x] #2 If confirmed, address the root cause. Test service downtime and restart in a multi-user VM. Verify an unauthorized listener cannot receive substituter or relay requests and normal service resumes.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Re-confirmed at cb514df before remediation. GitLab routing VM job 19663 stopped both units and demonstrated that unprivileged alice could bind and listen on 127.0.0.1 ports 8082 and 8083 with SO_REUSEADDR. Control bind on port 0 succeeded. http://10.200.200.10/radix63/topics/nix-p2p/-/jobs/19663

Verified on 2731518. GitLab job 20087 passed the same multi-user attack, prompt rejection while stopped, private backend access checks, service restart, and fallback. Job 20088 independently passed the daemon-stopped Nix realization. The reservation requires active socket units. TASK-429 tracks pre-existing listeners at activation.
<!-- SECTION:NOTES:END -->
