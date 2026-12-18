//! Single sample for the paired process supervision benchmark.
use proc_supervisor::process_group::{ProcessJobRegistry, ProcessJobSpec};
use tokio::sync::mpsc;

fn main() {
    let (program, args, expected) = match std::env::args().nth(1).as_deref() {
        Some("idle") => ("sleep", vec!["3"], 0),
        Some("ready") => (
            "head",
            vec!["-c", "16777216", "/dev/zero"],
            16 * 1024 * 1024,
        ),
        _ => panic!("expected idle or ready"),
    };
    let (tx, mut rx) = mpsc::channel(64);
    let job = ProcessJobRegistry::default()
        .start_streaming(
            "stream-sample",
            ProcessJobSpec {
                program: program.into(),
                args: args.into_iter().map(Into::into).collect(),
                environment: Vec::new(),
                stdout_limit: Some(expected),
                stderr_limit: 1024,
            },
            tx,
            None,
        )
        .unwrap();
    let mut bytes = 0;
    while let Some(chunk) = rx.blocking_recv() {
        bytes += chunk.len();
    }
    let output = job.wait().unwrap();
    assert!(output.status.success());
    assert!(!output.stdout_exceeded_limit);
    assert_eq!(bytes, expected);
    println!("{bytes}");
}
