---
id: TASK-330
title: >-
  Re-port profile swarm/speedup/size arms and the mDNS e2e topology onto
  daemon-libp2p
status: To Do
assignee: []
created_date: '2026-12-03T20:49:00Z'
labels:
  - e2e
  - iroh-removal
dependencies: []
priority: medium
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
TASK-327 removed the iroh backend and the composite /bin/daemon. Two slow-tier pieces were built on them and are not yet re-ported:
1. scripts/profile_p2p.py swarm + speedup arms and scripts/sizeaxis.py ran on the e2e harness's iroh node-a/node-b holder topology (iroh-blobs store residency, IROH-SERVED-TOTAL counter). `just profile` now refuses before any pod; --discovery-only and --self-test still run. Port the arms onto the libp2p Pod topology (LIBP2P-SERVED-TOTAL, libp2p provider seeds) or retire them.
2. e2e_harness's mDNS topology (libp2p-mdns-bootstrap, libp2p-mdns-scope-isolation, measure-discovery-latency) launches consumers with --libp2p-leech. The composite ran those as kad SERVERS, satisfying the lone provider's put-quorum; daemon-libp2p runs consume-only as a kad CLIENT. Verify with podman; if the provider cannot announce, add a kad-server peer (router role) to the topology without changing what the oracles prove.
<!-- SECTION:DESCRIPTION:END -->
