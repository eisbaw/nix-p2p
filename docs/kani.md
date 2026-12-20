# Scheduled Kani verification

Run `nix develop .#kani -c just kani-full` from the repository root to reproduce
the scheduled check. The focused merge request proofs still use
`just kani PACKAGE HARNESS`.

The scheduled check finds explicit `#[kani::proof]` functions in each workspace
member's `src` tree and runs `just kani PACKAGE` for every package with proofs.
Keep function names unique within each package. Declare the attribute on a
line of its own, followed by any other harness attributes and a plain
`fn` declaration. Macro-generated harnesses, alternate syntaxes and proofs
outside the library need matching inventory support before use.

Each completed verification must match a discovered name exactly once.
A missing or repeated name, an unsuccessful verification, inconsistent
package totals, truncated output or a nonzero command exit fails the job.
The inventory tracks the current source. Review deletions of proof functions
or attributes in the diff, since removing a declaration changes the inventory.

The job records package durations, counts and status in `kani-summary.json`.
Raw verifier output can exceed the runner's log budget and include paths
and counterexamples. To investigate a failure, rerun the named package or
harness locally with `nix develop .#kani -c just kani PACKAGE HARNESS`.
Use `python3 scripts/kani_full.py --self-test` to test the parser alone.

## Negative controls

In separate disposable CI checkouts, edit the first proof in
`peer-fabric/src/record_store.rs` and run the full command above.

- Add `assert!(false);` as the first statement. The checker must reject the proof.
- On the pristine checkout, place `#[cfg(any())]` immediately above the
  function declaration, leaving `#[kani::proof]` in the source. Kani can
  succeed on the remaining proofs. The inventory comparison must fail and
  identify the omitted function.

A passing proof covers its model, assumptions and unwinding bounds. The
scheduled check does not exercise unmodeled network or operating system behavior.

## GitLab schedule

Use the default branch and set the pipeline schedule variable
`SECURITY_SUITE=proofs`. This selects only the full Kani job. Use a separate
schedule with `SECURITY_SUITE=resources` for [resource stress](resource-lifecycle.md).
Merge requests and default branch pushes run the focused proofs, namespace
canaries, resource smoke tests and threat model automatically.
