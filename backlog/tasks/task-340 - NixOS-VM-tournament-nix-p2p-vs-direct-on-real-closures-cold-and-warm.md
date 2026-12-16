---
id: TASK-340
title: 'NixOS VM tournament: nix-p2p vs direct on real closures, cold and warm'
status: Done
assignee: []
created_date: '2026-12-04T10:28:00Z'
updated_date: '2026-12-16T16:37:00Z'
labels:
  - performance
  - vm-test
  - lan-share
dependencies: []
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
A hermetic KVM NixOS VM test (no internet: VM tests run in the build sandbox) that compares fetching a REAL nixpkgs closure through nix-p2p against fetching it directly, closer to the owner's machines than the podman lab (scripts/lan_overhead.py): the shipped services.nix-p2p module (nixos/nix-p2p.nix) with its systemd units, a real multi-user nix-daemon on the consumer, real NAR sizes, and per-link tc netem shaping. None of the existing VM tests does this (vm-test.nix = S2 correctness, nat-vm-test.nix = NAT traversal, upstream-routing = systemd confinement, mainline-rendezvous = BEP5, value-thesis = peer wire bytes vs CDN for 3 single paths via curl). Reuse value-thesis-vm-test.nix / vm-test.nix patterns.

Topology: upstream (a signed binary cache of the measured closure, shaped to cache.nixos.org RTT + bandwidth MEASURED from the build host and recorded with the result), consumer (nix-daemon + nix-p2p lan-share, nix-p2p at priority 10 and the upstream at 50, as deployed), peer (lan-share, holds the closure), optional second peer for the 'half' arm; LAN links shaped to a configurable RTT (default LAN ~1 ms; a WireGuard-like 20 ms variant).

Arms: direct (consumer Nix -> upstream only), nix-p2p with peer holding the whole closure, holding half, no peer, and peer frozen (pause the peer VM / SIGSTOP the daemon) - each COLD (fresh client store and Nix narinfo cache) and WARM (same closure again into a fresh store, Nix narinfo cache warm), with repeats and medians; integer ms (no-floats rule).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Closure is a real nixpkgs closure of >= 100 paths with realistic sizes (named in the result)
- [ ] #2 Upstream link shaping comes from a host measurement of cache.nixos.org (RTT, bandwidth) recorded with the result
- [ ] #3 All arms x cold/warm measured with nix-store --realise through the real nix-daemon; medians of >= 3 runs
- [ ] #4 Output: JSON + a human table (arm, cold, warm, vs direct); a just recipe; documented runtime
- [ ] #5 Results recorded in the task notes, with an honest note of what the VM setup does not model (CDN edge, HTTP/2, TLS)
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-16 verification close: AC#1-#4 satisfied by the harness and recorded runs (evidence/task-340/20261204T122402Z: mpv, 182/288 paths, 188 MiB compressed; cdn-link.json host-measured RTT 46ms/bw 9.3MB/s and recorded in results.json; all arms x cold/warm via NIX_REMOTE=daemon nix-store --realise, medians of 3; JSON+table+just recipe, runtime documented). AC#5: results were recorded under TASK-341/348/352/353/404 instead of here - now noted. HONEST NOT-MODELLED: the VM upstream is a plain-HTTP/1.1 nginx serving cache.nixos.org's own bytes, so CDN edge caching, HTTP/2 and TLS are not modelled; deployed-host parity is the live-overhead walk (TASK-400).
<!-- SECTION:NOTES:END -->
