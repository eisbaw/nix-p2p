# libp2p-dcutr 0.15.0

Vendored from the crates.io archive with SHA-256
`d78e2108e262a7a1c4d547bbed120c3b095864f3f093ad19cf510b1785d472c9`.
See .cargo_vcs_info.json for the upstream revision. The application uses
the workspace lockfile. Run the lifecycle tests with
`cargo test --manifest-path vendor/libp2p-dcutr/Cargo.toml --lib security_egress`.

The local patch filters candidates before each direct dial (SEC-90), releases
attempt state on completion and relay teardown (SEC-91), and limits incoming
and outgoing negotiations per circuit (SEC-93). The fabric tests enable
`test-injection` to exercise the handler and the behaviour via `just cargo-test`.
