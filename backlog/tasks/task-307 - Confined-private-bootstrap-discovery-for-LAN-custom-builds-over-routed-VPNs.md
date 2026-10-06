---
id: TASK-307
title: Confined private bootstrap discovery for LAN custom builds over routed VPNs
status: Done
assignee: []
created_date: '2026-09-29 17:41'
updated_date: '2026-09-30 19:45'
labels:
  - lan
  - discovery
  - e2e
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Deploy custom-output sharing across a routed private VPN. Existing lan-share rejects every explicit bootstrap, leaving only link-local mDNS; peers on separate physical LANs cannot discover one another over ordinary WireGuard. Admit only explicitly configured direct private IP bootstrap addresses under the existing scoped dial/identify/serve guards, preserve default-off custom signing and no public publication, and verify a no-mDNS multi-node custom-output realization before deployment.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Old behavior fails a no-mDNS private-bootstrap custom-output regression; fixed behavior realizes the exact signed output with builds disabled and actual peer payload evidence.
- [x] #2 Every configured bootstrap is validated; global, DNS, relay, wildcard, compound and mixed safe/unsafe sets fail closed before network startup.
- [x] #3 Same-LAN mDNS behavior stays covered; private bootstrap works after restart with stable identity and no public discovery or metadata dependency.
- [x] #4 Remote pinned QA, parallel architecture review and required E2E gates pass before commit; docs state address and trust requirements honestly.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Architecture reviewed the narrow design: reuse existing strict direct-private-address provenance for every bootstrap; preserve provider-address refusal, scoped identify/dial/serve boundaries, default-off signing and signature enforcement. Existing live deployments bind only physical LAN addresses and exclude the tunnel interface. Added a no-mDNS custom-output test using a content-free private router; old production guard has not yet been changed. Same-bridge test proves static discovery, not WireGuard routing; live tunnel routing will be verified separately.

Review corrected bootstrap documentation: dial scheduling is not connectivity; later bootstrap failure may be nonfatal. Strengthened no-mDNS oracle to reject unconditional startup activation as well as discovery events. Two initial test attempts failed in harness startup (missing router flag, then unavailable curl), not the product; corrected before claiming a baseline failure.

Observed baseline failure on prior implementation: pinned nix develop -c just e2e --only libp2p-lan-custom-private-bootstrap exited 1, scenario 0/1 checks, 111.1s. Producer failed startup with the old blanket --libp2p-bootstrap publication refusal despite a direct private-IP bootstrap. This is the product baseline; preceding harness startup failures are separate.

Implemented strict private-bootstrap admission, negative address coverage and no-mDNS custom-build regression on tree 2dab0a59f68452b573214f330647b1039a29d329. Architecture approved; lint passed 21/21. Final just test failed five unchanged Iroh publication-authority startup tests at their 10s deadline; an earlier run of the identical binary passed 93/93. One traced authority-only diagnostic later passed 37/37; five fixed unloaded samples of the full identical binary on an idle runner passed 5/5. These diagnostics do not clear the failed full gate or prove its cause. Final just e2e failed during image construction: daemon-libp2p release test seed_stays_discoverable_and_fetchable_past_ttl_with_resign failed to observe a refreshed sequence greater than 4 (57.80s overall). No Podman scenarios ran and e2e-full did not start. Owner now requires verification in CI only: all SSH-launched testing stopped, services unchanged, no deployment. CI is being extended to run both just e2e and just e2e-full. Existing pre-commit E2E requirement conflicts with needing a pushed draft commit for CI; exception requested, not assumed.

Owner instructed: poll for CI and deploy on pass. This authorizes the draft commit/push required to run the reviewed changes in CI despite the pre-commit gate placement conflict. Deployment remains conditional on passing CI; no prior failure is treated as passing. All further suites run through CI, not SSH on live nodes.

CI PASS on commit a2482234e66d59f2806de29ee13c28ce2f10469d (tree 7da8379f84e9b35a27a5399075c6e0afbb3fa0ef): https://github.com/eisbaw/nix-p2p/actions/runs/36633148530 . Pinned nix develop -c just build, just lint, just test and commit-message check passed. nix develop -c just e2e passed 18/18 scenarios in 1060.5s; nix develop -c just e2e-full passed 48/48 in 2024.4s. The custom mDNS case passed 37/37 and private-bootstrap case 38/38 in both suites. Logs prove fresh producer build, consumer realization with both build mechanisms disabled, matching bytes/NarHash, actual libp2p payload serve, no upstream metadata dependency, restart/expiry/alias behavior, and rejection of untrusted metadata and corrupt payload. Private bootstrap test uses distinct stores on a container bridge with mDNS disabled; this is not a live WireGuard routing proof. Host deployment remains pending separate host CI. Previous failed runs remain recorded; the GitHub run is the passing gate, not a reinterpretation of those failures.

Upstream CI is fully green, but deployment remains gated: the host installation VM started the signed-custom-build daemon and passed HTTP/public-cache/trusted-key/source-key permission checks, then failed a new assertion that expected systemctl show to render LoadCredential. systemd exposes that property as structured a(ss), unsupported by the show printer. Prepared a test-only fix to query the typed D-Bus property with busctl JSON; actual loaded credential byte comparison and permission checks remain. This failed host gate is not treated as a deployment pass.

The next host CI passed the typed LoadCredential mapping but failed a combined loaded-key comparison/mode command with no diagnostic output; the failing subcommand is not known. Source inspection shows systemd can grant DynamicUser access through a named-user ACL whose mask appears as group-class mode bits. Replaced the permission approximation with exact numeric ownership, mode and ACL assertions tied to the effective service UID, separated byte comparison diagnostics, and checked read-only mount options inside the service root/mount namespace. This test-only change needs renewed host CI; no deployment yet.

Final host installation CI passed on the merged host feature commit: configuration evaluation and nix develop -c just e2e both succeeded. The VM observed root-owned mode0440 with only the actual DynamicUser read ACL, passed exact loaded/source key byte comparison, and verified a read-only credential mount inside the service namespace. The previous mode-only assertion was incorrect for that ACL representation. Deployment has now begun after all required upstream and host gates passed; final per-host activation results remain pending.

After all gates passed, two remote hosts were activated with the pinned a248223 daemon, protected per-host signing credentials and explicit private tunnel bootstrap addresses. Service-specific restart/reload lists were limited to nix-p2p, firewall and nix-daemon, apart from routine activation units; separate candidate comparisons confirmed unrelated application and boot components were preserved. Both daemon startups report custom-build sharing enabled, both localhost cache-info endpoints respond successfully, and established peer TCP connections between the private tunnel addresses were observed; route queries identify the tunnel interface. This is deployment health evidence, not a new live-host realization test. As instructed, no SSH-launched E2E was performed. The laptop configuration is prepared and persisted without touching unrelated edits, but activation awaits local OS authentication in its terminal.

Owner changed the laptop delivery scope to configuration-only: commit the LAN changes in the primary configuration repository and do not switch. Completed that scoped commit (2d01d22), containing only nine LAN configuration lines and the four owned module/documentation files. Parallel QA and architecture reviews passed; staged Nix syntax and whitespace checks passed. The unrelated unstaged diff checksum was identical before and after commit. No laptop activation or credential installation occurred, and no push was performed. The repository has no just e2e recipe; the previously recorded upstream and shared-wrapper host CI are the runtime evidence, not a laptop full-system test. All requested work under the revised scope is complete; future laptop activation requires separately provisioning the documented credential.
<!-- SECTION:NOTES:END -->
