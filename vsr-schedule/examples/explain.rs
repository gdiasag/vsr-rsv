//! Replays one seed's shrunk schedule step by step, printing cluster state.
use vsr_schedule::view_change::{self, Config, Step, World};

fn main() {
    let seed: u64 = std::env::args().nth(1).unwrap().parse().unwrap();
    let config = Config::default();
    let Some(f) = view_change::check_seed(seed, &config) else {
        println!("seed {seed} passes");
        return;
    };
    println!("{f}");
    let mut w = World::new(config.replica_count);
    w.pause(&f.paused);
    let dump = |w: &World, label: &str| {
        let s: Vec<String> = w
            .replicas
            .values()
            .map(|r| {
                format!(
                    "r{}: v{} {:?} op{} c{} svc={} dvc={} sv={} recv_dvc={}",
                    r.id,
                    r.view_number,
                    r.status,
                    r.op_number,
                    r.commit_number,
                    r.sent_svc as u8,
                    r.sent_dvc as u8,
                    r.sent_sv as u8,
                    r.recv_dvc.len()
                )
            })
            .collect();
        println!("  {label}\n    {}", s.join("\n    "));
    };
    for (i, step) in f.schedule.iter().enumerate() {
        w.apply(step);
        println!("{i}. {step}");
        dump(&w, "after");
    }
    println!("--- healing ---");
    w.heal(16);
    dump(&w, "final");
    println!("  convergence: {:?}", view_change::check_convergence(&w));
    let _ = Step::Timer(1);
}
