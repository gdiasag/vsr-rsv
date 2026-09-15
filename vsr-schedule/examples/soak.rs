//! Sweeps a seed range over one target, reporting the first failure.
//!
//!     soak [view-change|state-transfer] <lo> <hi>
use std::collections::BTreeMap;

macro_rules! sweep {
    ($m:path, $lo:expr, $hi:expr) => {{
        use $m as target;
        let config = target::Config::default();
        let mut failures = 0usize;
        let mut kinds: BTreeMap<&'static str, usize> = BTreeMap::new();
        let mut first = None;
        for seed in $lo..$hi {
            if let Some(f) = target::check_seed(seed, &config) {
                failures += 1;
                let label = match &f.violation {
                    target::Violation::Invariant { name, .. } => *name,
                    target::Violation::Structure { .. } => "malformed state",
                    target::Violation::NoConvergence { .. } => "ConvergenceToView",
                    target::Violation::NotAllOrNothing { .. } => "OpEventuallyAllOrNothing",
                };
                *kinds.entry(label).or_insert(0) += 1;
                if first.is_none() {
                    first = Some(f);
                }
            }
        }
        println!("{failures}/{} seeds failed", $hi - $lo);
        for (k, n) in &kinds {
            println!("  {k}: {n}");
        }
        if let Some(f) = first {
            println!("\nfirst:\n{f}");
        }
        failures
    }};
}

fn main() {
    let mut args = std::env::args().skip(1);
    let spec = args.next().unwrap_or_else(|| "view-change".into());
    let lo: u64 = args.next().unwrap_or_else(|| "0".into()).parse().unwrap();
    let hi: u64 = args
        .next()
        .unwrap_or_else(|| "1000".into())
        .parse()
        .unwrap();
    println!("{spec}: seeds {lo}..{hi}");
    let failures = match spec.as_str() {
        "view-change" => sweep!(vsr_schedule::view_change, lo, hi),
        "state-transfer" => sweep!(vsr_schedule::state_transfer, lo, hi),
        other => {
            eprintln!("unknown spec {other}");
            std::process::exit(2);
        }
    };
    if failures > 0 {
        std::process::exit(1);
    }
}
