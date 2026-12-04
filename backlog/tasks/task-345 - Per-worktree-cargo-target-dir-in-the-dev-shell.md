---
id: TASK-345
title: Per-worktree cargo target dir in the dev shell
status: To Do
assignee: []
created_date: '2026-12-04T20:54:00Z'
labels:
  - tooling
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Found during TASK-344: all git worktrees share CARGO_TARGET_DIR ~/.cache/nix-p2p-target (set by the dev shell). Cargo does not tell two worktrees' copies of the same workspace crate apart, so concurrent builds in two worktrees mix sources (TASK-344's clippy compiled against TASK-341's peer-fabric), and a 'cargo clean -p' in one worktree deletes the other's artifacts (104 GiB). Make the target dir per worktree (e.g. derived from the worktree root path), keeping one dir for the main checkout, and say how to reclaim old ones.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Two worktrees building at once never share workspace-crate artifacts
- [ ] #2 The main checkout keeps its existing target dir (no full rebuild)
- [ ] #3 Documented, including cleanup of stale per-worktree dirs
<!-- AC:END -->
