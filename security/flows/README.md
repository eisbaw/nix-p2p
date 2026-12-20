# Disclosure pilot

Run `nix develop -c just security-flows` on Linux x86-64. The outer shell
supplies Just. The inner shell pins Paralegal and its rustc driver separately
from production. Cargo uses both lockfiles. The job starts with an empty target
directory. It records wall time including builds and analysis time separately.
Only the aggregate report in `artifacts/disclosure.txt` is uploaded for 14 days.

The TASK-541 policy treats LAN inventory as private. Even a derived ContentKey
can reveal membership. The probes copy the checked-out key derivation and
StorePath rendering methods into a temporary crate. The sources, proof result,
publication calls and log writers are synthetic. This measures data dependence
across selected boundaries. It does not check the signature gate, reachability
of a real network send, dynamic dispatch, or cross-process disclosure.

The runtime test checks the actual bytes at each boundary before static analysis.
Replacing default rendering with an identity function must fail it. A missed leak,
a false alarm, a missing marker or a missing authorized flow fails the pilot job.
The job is advisory.

| Boundary | Sink | Private flow expected |
|---|---|---|
| LAN hash through key derivation | publish | yes |
| Proven public hash through key derivation | publish_verified | no |
| Direct path | diagnostic | yes |
| Default path rendering | safe_log | no |
| Verbose rendering via generic trait forwarded to public output | trait_log | yes |
| Same-thread channel | queued_log | yes |
| Async function and await | async_log | yes |

## CodeQL decision

The [CLI terms](https://github.com/github/codeql-cli-binaries/blob/main/LICENSE.md#use-rights-scope-of-license)
limit automated database creation. The active GitLab repository is private
and includes changes absent from the GitHub release. No covering paid license
has been established. Keep CodeQL disabled here. No database was created or
uploaded and there are no CodeQL accuracy or timing measurements.

`Disclosure.ql` is an uncompiled candidate based on the
[Rust data-flow API](https://codeql.github.com/docs/codeql-language-guides/analyzing-data-flow-in-rust/).
It is scoped to the isolated crate. The default-only renderer is a barrier
whose behavior the runtime test checks. Treating every renderer as a barrier
would hide the trait leak. The independently proven input is public.
The publication call itself is never a barrier.

If licensed, pin a compatible Linux x86-64 Rust bundle and query pack before
testing on the private runner. Run the same generated crate and oracle, check
that all three sources and seven sink calls resolve. Require a positive
control path from proven_hash to publish_verified. Exclude that control
from private findings and compare distinct
reported sink names against the table. Count misses out of five and false
alarms out of two. Record extraction and query time separately. Keep database,
graph, paths, source text and raw diagnostics out of artifacts. Retain only
case names, booleans and elapsed times. Use the runtime check as the baseline
until an analyzer demonstrates useful coverage.

## Adoption decision

GitLab job 40098 ran the seven cases on revision 280a4d1a. Paralegal
reported four of five planted leaks, missing the same-thread channel. It
flagged one of two safe cases, the redacted path. The independently proven
hash reached the authorized sink without private taint. Graph analysis took
5.475 seconds. The script took 125 seconds including compilation, excluding
Nix setup. These counts apply only to these seven probes.

Keep the analyzer manual on merge requests. Rerun it when evaluating changes
to the tool or its models. The pilot continues to fail on any discrepancy.
Use `nix develop -c just security-disclosure-oracle` as the required check on
changes to the inputs. It demonstrates that a deliberately exposed StorePath
fails before testing the restored methods. Neither result certifies all
publication or logging call sites.
