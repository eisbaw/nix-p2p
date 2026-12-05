---
id: TASK-350
title: >-
  Docs review: README, TESTING, CLAUDE, PRD, docs/ against the code after
  TASK-327/335/337/340/341/344
status: Done
assignee: []
created_date: '2026-12-05T02:41:00Z'
labels: []
dependencies: []
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Docs-only review on branch docs-review. Fixed stale iroh/composite-daemon claims, LAN holdings v2 / calibration / link-memory / liveness, lan-overhead gate, VM tournament, CI on GitHub+GitLab, figures 4 and 5. Found, not fixed (code): daemon_libp2p::init_tracing reads RUST_LOG only as a global level, so RUST_LOG=info,narinfo_race=debug (vm-tournament, lan-overhead) drops NARINFO-RACE; daemon-libp2p has no --help; lan_overhead.py docstring and the Justfile comment still say 'gates nothing' though the run exits 1 on a gate failure.
<!-- SECTION:DESCRIPTION:END -->
