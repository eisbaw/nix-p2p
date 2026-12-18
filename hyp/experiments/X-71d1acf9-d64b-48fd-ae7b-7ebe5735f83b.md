---
id: X-71d1acf9-d64b-48fd-ae7b-7ebe5735f83b
title: Trace locator, actual connection reuse, admission and stream opening at concurrency 1, 4 and 16
tags: []
archived: false
created_at: 2026-12-18T21:38:00.359182618+00:00
updated_at: 2026-12-18T21:38:00.359184842+00:00
kind: experiment
hypothesis: H-964349d6-9039-445e-9bb4-b4f580b13d02
targets:
- id: H-964349d6-9039-445e-9bb4-b4f580b13d02
  revision: 622b9db32d691285536d40fb1007db59f83dddef26b97cece8f6a7a3f0eef888
  title: Concurrent address resolution delays reuse of an authorized live route
  body: |-
    {
      "id": "H-964349d6-9039-445e-9bb4-b4f580b13d02",
      "title": "Concurrent address resolution delays reuse of an authorized live route",
      "tags": [
        "warm-lan"
      ],
      "archived": false,
      "created_at": "2026-12-18T21:38:00.359136453+00:00",
      "updated_at": "2026-12-18T21:38:00.359136923+00:00",
      "kind": "hypothesis",
      "scope": "",
      "assumptions": "",
      "lifecycle": "draft",
      "untestable_reason": ""
    }
status: planned
---
Trace locator, actual connection reuse, admission and stream opening at concurrency 1, 4 and 16. Compare coalescing only identical authorized lookups. Preserve offer binding, expiry, replay, revocation and connection checks.