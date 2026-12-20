use anyhow::{ensure, Result};
use paralegal_pdg::Identifier;
use paralegal_policy::{Context, EdgeSelection, SPDGGenCommand};
use std::time::Instant;

fn main() -> Result<()> {
    let start = Instant::now();
    let graph = SPDGGenCommand::global().run(std::env::args().nth(1).unwrap())?;
    let ctx = graph.build_context(Default::default())?;
    let marked = |label| {
        ctx.nodes_marked_any_way(Identifier::new_intern(label))
            .collect::<Vec<_>>()
    };
    let private = marked("private");
    let approved = marked("approved");
    ensure!(
        !private.is_empty() && !approved.is_empty(),
        "missing source markers"
    );
    let mut missed = 0;
    let mut false_alarms = 0;
    for (name, leak) in [
        ("dht", true),
        ("log", true),
        ("allowed", false),
        ("redacted", false),
        ("via_trait", true),
        ("channel", true),
        ("via_async", true),
    ] {
        let sinks = marked(name);
        ensure!(!sinks.is_empty(), "missing sink {name}");
        if name != "allowed" {
            ensure!(
                private.iter().any(|source| sinks
                    .iter()
                    .any(|sink| sink.controller_id() == source.controller_id())),
                "missing private source in {name}"
            );
        }
        let flows = |from: &[_]| ctx.any_flows(from, &sinks, EdgeSelection::Data).is_some();
        let found = flows(&private);
        if name == "allowed" {
            ensure!(
                flows(&approved),
                "approved data failed to reach publication"
            );
        }
        missed += usize::from(leak && !found);
        false_alarms += usize::from(!leak && found);
        println!("RESULT sink={name} expected_private={leak} observed_private={found}");
    }
    println!(
        "RESULT missed={missed}/5 false_alarms={false_alarms}/2 analysis_ms={}",
        start.elapsed().as_millis()
    );
    ensure!(
        missed + false_alarms == 0,
        "flow pilot missed its precision target"
    );
    Ok(())
}
