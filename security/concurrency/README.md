# Ownership models

Run `nix develop -c just security-loom mr` for one preemption per execution,
or replace `mr` with `deep` for three. Both profiles use two threads per
model and a 500-branch ceiling. Exceeding the ceiling fails the check.
The independent Cargo workspace keeps Loom out of daemon builds.

The recipe first omits a global decrement and requires the lost-reservation
assertion to fail. It then checks all three models with cleanup enabled.
To replay the failure directly in the development shell, run
`cargo test --locked --manifest-path security/concurrency/Cargo.toml --test ownership planted_leak -- --ignored --exact`.
Use the same command with the reported test name and omit `--ignored`
for a real failure. Set `MODEL_DEPTH=deep` to reproduce a scheduled run.

Review the model alongside changes to these boundaries:

- `fabric-libp2p/src/nar.rs` — `PeerServeCounts::admit` reserves a global
  slot by CAS, then applies the peer limit under a mutex. Dropping
  `ServeCountPermit` releases the peer slot first. The model reduces
  the two ceilings to two and one and checks both refusal and cancellation.
- `proc-supervisor/src/task_supervisor.rs` — `spawn_inner` and
  `begin_shutdown` serialize the closing flag and FIFO command submission
  through one gate. A vector models successful queue writes with space
  for one spawn and the reserved marker. The manager is outside the model.
- `daemon-core/src/prefetch.rs` — `Flight::register` and owner drop
  serialize replacement of a single key. A condition variable represents
  Tokio watch closure. Cancellation must wake the old waiter or allow a
  replacement owner, with no dangling registration.

These are reduced models. They do not execute Tokio or automatically track
source changes. Keep the corresponding Rust integration tests enabled.
