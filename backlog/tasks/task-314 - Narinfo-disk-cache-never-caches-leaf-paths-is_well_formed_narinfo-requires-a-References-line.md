---
id: TASK-314
title: >-
  Narinfo disk cache never caches leaf paths: is_well_formed_narinfo requires a
  References line
status: Done
assignee: []
created_date: 2026-10-07 05:32
updated_date: '2026-12-16T15:43:00Z'
labels:
  - bug
  - performance
  - overhead
dependencies: []
references:
  - daemon-core/src/narinfo_cache.rs
  - scripts/live_overhead.py
priority: high
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
cache.nixos.org omits the `References:` line, or sends it empty, for store paths with no references. Examples: z75nd9fcvqkdnc57sk27c5wvxzl2407a (kvsetkeys-1.19-tex, fixed-output CA) and the input-addressed zd1211-firmware, xz-5.8.4-man and dbus-1.16.2-doc have no line; xgcc-libgcc has an empty `References: `.

Two functions assume the line is present:
1. `is_well_formed_narinfo` (daemon-core/src/narinfo_cache.rs). It is used when writing to the narinfo disk cache (`cacheable`) and when reading back (positive entries are discarded). A narinfo without the line is never cached, so the daemon logs `narinfo-cache: upstream narinfo for <h> not cacheable (<n> bytes); not caching` and every later request pays the full cold-narinfo cost again (TASK-309). On the deployed host this happened 489 times in the 7 days before 2026-10-07.
2. `public_allowlist::prove_public`, which returns `MissingField("References")`; the test `guard_missing_field_bites_absent_references` pins this. As a result `public_allowlist.learn` rejects these leaf public paths and they never enter the public allowlist, which likely keeps them out of resharing.

`validate_lan_metadata` also uses `prove_public`, but LAN-signed narinfos always carry References (`LanSigningKey::sign`), so LAN metadata is unaffected.

Nix treats a missing References as the empty set. The signature fingerprint Nix verifies is `1;StorePath;NarHash;NarSize;` with an empty reference list, so accepting an absent line does not weaken trust.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 A narinfo with an absent or empty References line is cached and served from the disk cache; unit tests use both real body shapes.
- [x] #2 `public_allowlist::prove_public` accepts an absent References line as the empty set, verifying the signature over the fingerprint with empty references. The pinned test `guard_missing_field_bites_absent_references` is deliberately inverted, and other missing required fields (StorePath, NarHash, NarSize, Sig) are still rejected.
- [ ] #3 `just live-overhead narinfo` on texlive paths shows a second request for the same leaf path served from the disk cache (latency at the control level, no `not cacheable` journal line).
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-12-14 multi-model review re-confirmed this at a48e003 (Astra 6.2 #13): daemon-core/tests/real-corpus/coreutils.narinfo omits References and is rejected by both prove_public and the disk validator; the real-corpus test does not exercise these gates. Use that fixture through proof, cache install and cache hit.

Merged ef6407c (commit c182c91). AC#1/#2: real signed coreutils narinfo (absent References) proves, is cacheable, repeat served from disk (upstream hits 1); with the old rule the repeat test gets 2 hits and the proof test panics. guard_missing_field_bites_absent_references replaced by an_absent_references_line_is_the_empty_set (a forged reference still BadSignature). Gates: just fmt-check, clippy, cargo-test 90 suites 1231 passed 0 failed. AC#3 open: needs just live-overhead narinfo on the deployed host (owner).
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Landed (4855bd4 close notes): absent References = empty set, leaf narinfos cacheable. Residual AC#3 (deployed-host verification) rides the TASK-400 rebuild.
<!-- SECTION:FINAL_SUMMARY:END -->
