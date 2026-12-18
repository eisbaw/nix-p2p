---
id: H-4b73fcfa-98cd-4b5b-b832-27a4aaee459e
title: The mid-body projection sends too many concurrent transfers to the same origin
tags:
- warm-lan
archived: false
created_at: 2026-12-18T23:10:31.291107346+00:00
updated_at: 2026-12-18T23:10:31.291115270+00:00
kind: hypothesis
scope: ''
assumptions: ''
lifecycle: draft
untestable_reason: ''
---
Each stream compares its own remaining time with an upstream estimate for a whole NAR. Many streams can act on the same measurement while the shared uplink is filling. A valid alternative is that fallback actually saved time under overload.