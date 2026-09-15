//! Sweeps a seed range, reporting the first failure (or silence).
use vsr_schedule::view_change;

fn main() {
    let mut args = std::env::args().skip(1);
    let lo: u64 = args.next().unwrap_or_else(|| "0".into()).parse().unwrap();
    let hi: u64 = args
        .next()
        .unwrap_or_else(|| "1000".into())
        .parse()
        .unwrap();
    let config = view_change::Config::default();
    println!(
        "view-change: seeds {lo}..{hi}, {} chaos steps each",
        config.chaos_steps
    );

    let mut failures = 0;
    let mut first: Option<view_change::Failure> = None;
    let mut kinds = std::collections::BTreeMap::new();
    for seed in lo..hi {
        if let Some(f) = view_change::check_seed(seed, &config) {
            failures += 1;
            *kinds
                .entry(format!("{:?}", std::mem::discriminant(&f.violation)))
                .or_insert(0) += 1;
            let label = match &f.violation {
                view_change::Violation::Invariant { name, .. } => name.to_string(),
                view_change::Violation::Structure { .. } => "Structure".into(),
                view_change::Violation::NoConvergence { .. } => "NoConvergence".into(),
                view_change::Violation::NotAllOrNothing { .. } => "OpEventuallyAllOrNothing".into(),
            };
            *kinds.entry(label).or_insert(0) += 1;
            if first.is_none() {
                first = Some(f);
            }
        }
    }
    println!("{failures}/{} seeds failed", hi - lo);
    for (k, n) in &kinds {
        if !k.starts_with("Discriminant") {
            println!("  {k}: {n}");
        }
    }
    if let Some(f) = first {
        println!("\nfirst:\n{f}");
    }
}
