---
id: TASK-308.4
title: Recognize completed HTTP bodies without a final empty poll
status: Done
assignee: []
created_date: '2026-10-05 08:39'
updated_date: '2026-10-05 11:40'
labels: []
dependencies: []
parent_task_id: TASK-308
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
The routed-upstream NixOS VM on b947d90 (CI run 37283391060, job 111676920271) successfully realized and verified a fresh signed input-addressed output through both local services in 576ms, with metadata HTTP200 in166ms. Both daemons nevertheless logged substitution-aborted with all296bytes, causing the unchanged completion-provenance oracle to fail. LoggingBody and BoundedBody hide authoritative inner end-of-stream; Hyper can stop polling after a fixed-length final frame. Related completed TASK-31 tests always drain through an extra None poll and miss this boundary.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Regression covers consuming a final fixed-length frame then dropping without another poll, including initially empty bodies.
- [x] #2 Authoritative EOF reaches accounting through the bound wrapper; partial drops, pending terminal errors and oversized transfers stay aborted, never inferred complete from size equality.
- [x] #3 Unchanged real multi-node NixOS VM completion-log oracle and required CI gates pass on the fix, with observed evidence recorded.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
On 8c617ad, CI run 37285467593/job111683364087 now logs completed296-byte transfers in BOTH daemon units, and the unchanged VM primary-only realization verifies the signed output in556ms (metadata175ms). Interface-denial, foreign-signature rejection and helper-outage fallback arms also completed. The overall VM still failed at the final nix config show probe because nix-command was not enabled for that inspection; this is a test-command defect, not a passing gate. Correcting the probe explicitly; unit/full-suite completion remains pending.

Exact revision 9de0f51b6a7ea14f702352b5a203ddac44e489ae passed CI https://github.com/eisbaw/nix-p2p/actions/runs/37295376637: build/lint/test, targeted metadata 204/204, normal Podman 19/19 (1231.8s), full Podman 49/49 (2145.3s), and routed NixOS VM (metadata239ms; signed primary-only realization744ms). Commands ran in nix develop: just e2e --only substituter-errors, just e2e, just e2e-full, just e2e-vm upstream-routing-vm-test. Optional broad self-hosted VM suite was skipped. EOF unit and real-TCP cases and unchanged VM completion assertions passed; partial/error/oversized bodies remain failures.
<!-- SECTION:NOTES:END -->
