//! Replays every path in a generated .node/.edge pair.
use std::path::Path;
use vsr_replay::graph::Graph;
use vsr_replay::state_transfer::driver::{run_path, Outcome};

fn main() {
    let mut args = std::env::args().skip(1);
    let node = args
        .next()
        .expect("usage: replay-st <.node> <.edge> [replica_count] [end_action]");
    let edge = args
        .next()
        .expect("usage: replay-st <.node> <.edge> [replica_count] [end_action]");
    let n: u32 = args.next().unwrap_or_else(|| "3".into()).parse().unwrap();
    let end = args.next().unwrap_or_else(|| "ReceiveNewState".into());

    let g = Graph::load(Path::new(&node), Path::new(&edge)).expect("load failed");
    println!(
        "{} paths, {} steps, {} complete (end action {end})",
        g.paths.len(),
        g.paths.iter().map(|p| p.len()).sum::<usize>(),
        g.complete_paths(&end).count()
    );

    let (mut passed, mut steps, mut failures) = (0usize, 0usize, Vec::new());
    for path in &g.paths {
        match run_path(&g, path, n) {
            Outcome::Passed { steps: s } => {
                passed += 1;
                steps += s;
            }
            Outcome::Failed(f) => failures.push(f),
        }
    }
    println!("\npassed {passed}/{} paths ({steps} steps)", g.paths.len());
    if failures.is_empty() {
        println!("no divergences");
        return;
    }
    println!("failed {}:", failures.len());
    for f in failures.iter().take(3) {
        println!("\n{f}");
    }
    std::process::exit(1);
}
