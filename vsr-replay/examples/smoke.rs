//! Loads a generated .node/.edge pair and recovers every action in it.
use std::collections::BTreeMap;
use std::path::Path;
use vsr_replay::action::recover;
use vsr_replay::graph::Graph;

fn main() {
    let mut args = std::env::args().skip(1);
    let node = args.next().expect("usage: smoke <.node> <.edge>");
    let edge = args.next().expect("usage: smoke <.node> <.edge>");
    let g = Graph::load(Path::new(&node), Path::new(&edge)).expect("load failed");
    println!("states {} | paths {} | steps {}", g.states.len(), g.paths.len(),
             g.paths.iter().map(|p| p.len()).sum::<usize>());

    let mut ok = 0usize;
    let mut failed: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut by_replica: BTreeMap<(&str, u32), usize> = BTreeMap::new();
    for path in &g.paths {
        let mut prev = &path.start;
        for step in &path.steps {
            let before = g.state(prev).unwrap();
            let after = g.state(&step.to).unwrap();
            match recover(&step.action, before, after) {
                Ok(a) => {
                    ok += 1;
                    *by_replica.entry((a.name(), a.replica())).or_insert(0) += 1;
                }
                Err(e) => {
                    let entry = failed.entry(step.action.clone()).or_insert((0, e.reason.clone()));
                    entry.0 += 1;
                }
            }
            prev = &step.to;
        }
    }
    println!("\nrecovered {ok} steps");
    if failed.is_empty() {
        println!("failures: none");
    } else {
        for (action, (n, why)) in &failed {
            println!("FAILED {action} x{n}: {why}");
        }
    }
    println!("\nrecovered (action, replica) distribution:");
    for ((a, r), n) in &by_replica {
        println!("  {a:<20} r{r}  {n}");
    }
}
