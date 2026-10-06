---
id: TASK-308.3
title: Separate routed upstream connectivity from scoped LAN peer confinement
status: Done
assignee: []
created_date: '2026-10-04 21:23'
updated_date: '2026-10-05 12:06'
labels: []
dependencies: []
parent_task_id: TASK-308
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Dogfooding exposed service RestrictNetworkInterfaces excluding the active VPN egress route, while an unrestricted client can reach the upstream. Reproduce interface-restricted upstream failure in a NixOS VM and design explicit configuration preserving intended peer scope. Do not silently permit all interfaces or deploy untested network changes.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 NixOS VM proves the denied route fails and explicitly permitted routed upstream succeeds with production service confinement.
- [x] #2 Peer discovery/publication remains within configured LAN/private scope and a negative arm enforces excluded interfaces.
- [x] #3 Host integration requirements and any remaining deployment work are stated accurately.
- [x] #4 With NIX_CONFIG unset, fresh ordinary fetches avoid preferred-cache 502 retries and the roughly 33-second regression; record latency against direct upstream without masking primary failure.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
CI capability check: the existing VM truth-layer workflow requires a self-hosted runner labeled kvm. Repository runner inventory returned total_count=0. The GitHub-hosted Podman regression for metadata/client fallback remains independently runnable. No restricted-interface VM result and no network-confinement fix/deployment are claimed.

Post-deployment ordinary-fetch check, with NIX_CONFIG explicitly unset and configured substituters unchanged: figlet and cmatrix were physically absent and invalid before realization. Both nix-store --realise commands exited 0 after downloading from cache.nixos.org (32s and 33s), then nix-store --verify-path passed; cmatrix -V ran successfully. Both first printed preferred localhost 502 errors/retries. This proves usable client recovery, not repaired daemon upstream connectivity. The routed-interface issue remains open.

Owner requested elimination of the observed fetch latency. Architecture review supports an opt-in independent loopback upstream-only service: peer daemon retains interface confinement, HTTP egress follows normal routing, direct Nix fallback remains the configured external cache. Investigating a dedicated GitHub-hosted KVM job rather than treating the old self-hosted runner restriction as universal. Test execution is pending; no routed-egress fix is claimed yet.

Added a test-first three-node NixOS VM regression and hosted KVM CI job. Narrow Nix evaluation passed; no VM was run locally. The old confined process is a control; the future opt-in helper will be enabled only on the positive client. Runtime input-addressed origin builds, primary-only untrusted Nix realization, foreign-signature rejection, permitted/forbidden peer ingress and helper-outage fallback are asserted. CI runtime reproduction is still pending. The draft CI bootstrap exception is required because E2E belongs in CI; no pre-commit E2E pass is claimed for this test-first tree.

Baseline reproduced on 303c9508e13301b982c62ace03eccb97e48f9b96 in CI run 37282181533, hosted KVM job 111672570934. Command: nix develop -c just e2e-vm upstream-routing-vm-test. Three VMs booted, runtime input-addressed origin builds succeeded, consumers were physically empty, direct origin was reachable, and the restricted legacy control returned 502 with failed untrusted realization. The positive baseline reached the intended assertion: primary must work without direct fallback: 502 (metadata request 1061ms). This is real route-confinement reproduction, not a setup failure. The other baseline CI jobs were still running when the fix was prepared; they are not claimed as passing.

First fix b947d90 reached HTTP200 metadata in166ms and successful untrusted Nix realization in576ms on CI run37283391060/job111676920271. NarHash, verify-path and file-content checks passed through the primary-only chain. The overall VM remained RED at its unchanged completed-transfer journal assertion: both services incorrectly reported abortion after all296bytes. TASK-308.4 tracks the observed EOF-accounting defect; later interface/signature/outage arms have not yet executed, so do not claim the whole regression passed.

Hosted NixOS VM regression PASSED on exact commit94a227431c452c2d04796de201169312f79ab122 in CI run37286832002/job111687735939: test script43.48s, primary metadata244ms, signed primary-only Nix realization738ms. Both completion journals, content/hash verification, permitted/forbidden interface ingress, foreign-signature rejection, and helper-outage direct fallback passed. Command: nix develop -c just e2e-vm upstream-routing-vm-test. Build/unit and default/full Podman gates still pending. A separate temporary upstream-only diagnostic on the configured client reached public HTTPS metadata in465ms with TLS verification unchanged; it was stopped afterward and did not modify system services. Host activation and ordinary fresh Nix realization remain pending.

Exact revision 9de0f51b6a7ea14f702352b5a203ddac44e489ae passed CI https://github.com/eisbaw/nix-p2p/actions/runs/37295376637: build/lint/test, targeted metadata 204/204, normal Podman 19/19 (1231.8s), full Podman 49/49 (2145.3s), and routed NixOS VM (metadata239ms; signed primary-only realization744ms). Commands ran in nix develop: just e2e --only substituter-errors, just e2e, just e2e-full, just e2e-vm upstream-routing-vm-test. Optional broad self-hosted VM suite was skipped. Both remote hosts activated the tested revision and passed service/upstream/signature-enforcement/interface-boundary health checks. Configuration commits persisted. Laptop configuration committed but activation is awaiting local sudo authentication; fresh ordinary fetch timing remains pending, so AC4 stays open. No live-host E2E ran.

All three configured systems now run tested revision9de0f51. After client activation, ordinary nix-store --realise of a fresh public-cache bb output fetched7paths through the configured local cache in4896ms with NIX_CONFIG absent, no option overrides, no502/503/retries, require-sigs=true, verify-path and published NAR hash checks passing. Its same-body completion logs measured388ms HTTPS upstream and426ms through the local chain for1198222bytes; these are nested transfer timings, not a controlled full-realization benchmark. Previous32/33s measurements used different packages and are not a like-for-like speedup claim. A subsequent owner-requested sharing smoke check built a fresh8MiB random custom output once on a provider; two consumers with build inputs already present realized the same derivation in2034ms and1759ms through their normal local substituters. Neither rebuilt, both matched provider NAR/payload hashes, public narinfo returned404, provider routing and Bao serve logs confirmed peer payload. No config overrides or signature exceptions. A direct SSH attempt to import unsigned build inputs was rejected; those inputs were instead fetched through normal trusted substitution. Misleading peer completion/source logs are tracked separately; functional Nix imports and content verification succeeded.
<!-- SECTION:NOTES:END -->
