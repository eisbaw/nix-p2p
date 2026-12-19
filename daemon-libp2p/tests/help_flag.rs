//! Verify the shipped `daemon-libp2p` binary handles `--help` and `-h` with exit code 0,
//! writes usage and flags to stdout, and writes nothing to stderr.

use std::process::Command;

#[test]
fn help_and_short_h_exit_zero_and_print_usage_to_stdout() {
    let long = Command::new(env!("CARGO_BIN_EXE_daemon-libp2p"))
        .arg("--help")
        .output()
        .expect("run daemon-libp2p --help");
    assert!(
        long.status.success(),
        "--help must exit 0, got {:?}; stderr={}",
        long.status.code(),
        String::from_utf8_lossy(&long.stderr)
    );
    assert!(
        long.stderr.is_empty(),
        "--help must not write to stderr; got: {}",
        String::from_utf8_lossy(&long.stderr)
    );
    let long_stdout = String::from_utf8_lossy(&long.stdout);
    assert!(
        long_stdout.starts_with("Usage: daemon-libp2p"),
        "--help must start with usage line; got:\n{long_stdout}"
    );
    assert!(
        long_stdout.contains("--listen") && long_stdout.contains("--profile"),
        "--help must list daemon flags; got:\n{long_stdout}"
    );

    let short = Command::new(env!("CARGO_BIN_EXE_daemon-libp2p"))
        .arg("-h")
        .output()
        .expect("run daemon-libp2p -h");
    assert!(
        short.status.success(),
        "-h must exit 0, got {:?}; stderr={}",
        short.status.code(),
        String::from_utf8_lossy(&short.stderr)
    );
    assert!(
        short.stderr.is_empty(),
        "-h must not write to stderr; got: {}",
        String::from_utf8_lossy(&short.stderr)
    );
    assert_eq!(
        long.stdout, short.stdout,
        "-h and --help must print identical help output"
    );
}

#[test]
fn version_reports_the_workspace_release_without_starting_the_daemon() {
    let output = Command::new(env!("CARGO_BIN_EXE_daemon-libp2p"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    assert_eq!(
        output.stdout,
        concat!("daemon-libp2p ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
    );
}
