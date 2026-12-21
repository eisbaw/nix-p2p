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

## CodeQL pilot

Run `nix develop -c just security-codeql` on a licensed Linux x86-64 runner.
The repository owner confirmed paid coverage under the
[CLI terms](https://github.com/github/codeql-cli-binaries/blob/main/LICENSE.md#license-restrictions).
The project MIT license alone does not establish those rights. The GitLab
job is advisory and limited to same-project merge requests touching these
inputs. Use of the CLI requires a suitable license for your environment.

The checksum pins the Rust bundle to 2.27.7 and the embedded Rust library
to 0.2.27. The Nix shell provides a dated nightly with Rust sources because
the [extractor](https://github.com/github/codeql/blob/ddc0325ff08acb437bfaf503904ab96360fb169a/rust/extractor/src/toolchain.rs)
selects another compiler for stable builds. Rustup auto-install is disabled.
Build mode none still uses Cargo for macros and build scripts.

The query only applies to the isolated crate. It explicitly propagates
taint through discovery key derivation and treats the default-only renderer
as a barrier. The runtime test checks that assumption. General renderers
may expose the original value. The scorer requires three source functions
and eight sink functions to resolve, and requires a path from the proven
hash to the authorized sink. The eighth sink is a separate precision control.
Two channels use different senders and receivers. Logging the independent
public message must stay clean. Exactly three channel pairs must resolve
across all probes. Only synthetic case labels, counts and timings
go into the 14-day report. The temporary database and raw query outputs
are deleted on exit.

The initial CodeQL query in GitLab job 41607 found the DHT leak, missed
all four log leaks and raised no false alarms. Extraction took 251.747 s,
query and decoding took 271.017 s and the script took 553 s. Job 41747
found four of five leaks, missing the channel transfer, with no false
alarms. The script took 465 s. The revised
query models string conversions, unwrap, rendering, async forwarding and
await, plus a send and receive whose variables come from the same channel
tuple. These assumptions are specific to the probes. The channel model
does not handle clones, reassignment, delivery order or arbitrary queues.
Scores after adding these rules measure the custom model on its training
cases. They cannot establish accuracy on unseen daemon paths.

## Paralegal adoption decision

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
