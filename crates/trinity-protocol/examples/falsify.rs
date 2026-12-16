//! Attack the admission guarantees with random recall patterns.
//!
//! MODEL SIMULATION ONLY. Nothing here is measured on hardware.
//!
//! Usage: `cargo run --release --example falsify [seed]`

use trinity_protocol::proof::{Loan, LoanBook, Platform, RecoveryPath, Resource, Step, StepKind, Tier};
use trinity_protocol::sim::{misses_atomic_edf, misses_step_edf, random_scenario, Rng, Scenario};
use trinity_protocol::ResourceKind;

fn platform() -> Platform {
    let r = |name: &str, kind| Resource { name: name.into(), kind, capacity_bytes: None };
    Platform {
        resources: vec![
            r("cpu", ResourceKind::CpuTime),
            r("gpu:4080", ResourceKind::GpuTime),
            r("link:4080", ResourceKind::LinkBandwidth),
            r("gpu:580", ResourceKind::GpuTime),
            r("link:580", ResourceKind::LinkBandwidth),
        ],
        safety_ms: 0.0,
    }
}

fn random_book(rng: &mut Rng, required: Tier) -> LoanBook {
    let p = platform();
    let id = |n: &str| p.id(n).unwrap();
    let mut book = LoanBook::new(p.clone(), required);
    for loan_id in 0..(2 + rng.below(6)) as u64 {
        let mut paths = Vec::new();
        for _ in 0..1 + rng.below(3) {
            let step = |resource, kind, bound_ms| Step { resource, kind, bound_ms };
            let mut ms = || rng.range(0.2, 4.0);
            let (a, b) = (ms(), ms());
            let steps = match rng.below(4) {
                0 => vec![step(id("link:4080"), StepKind::Transfer, a), step(id("gpu:4080"), StepKind::Sync, b * 0.2)],
                1 => vec![step(id("cpu"), StepKind::Compute, a), step(id("link:4080"), StepKind::Transfer, b)],
                2 => vec![step(id("gpu:580"), StepKind::Compute, a), step(id("link:580"), StepKind::Transfer, b)],
                _ => vec![step(id("gpu:4080"), StepKind::Compute, a)],
            };
            paths.push(RecoveryPath { steps, backing: vec![] });
        }
        let _ = book.admit(Loan { id: loan_id, version: 1, deadline_ms: rng.range(3.0, 16.0), paths });
    }
    book
}

#[derive(Default)]
struct Tally {
    books: usize,
    loans: usize,
    scenarios: usize,
    scenarios_with_miss: usize,
    missed_deadlines: usize,
}

impl Tally {
    fn add(&mut self, misses: usize) {
        self.scenarios += 1;
        self.scenarios_with_miss += (misses > 0) as usize;
        self.missed_deadlines += misses;
    }
    fn print(&self, label: &str) {
        println!(
            "{label:<58} books {:>4}  loans {:>5}  scenarios {:>6}  with a miss {:>6} ({:.2}%)  missed deadlines {:>6}",
            self.books,
            self.loans,
            self.scenarios,
            self.scenarios_with_miss,
            100.0 * self.scenarios_with_miss as f64 / self.scenarios.max(1) as f64,
            self.missed_deadlines
        );
    }
}

fn main() {
    let seed = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(20261201u64);
    let mut rng = Rng(seed | 1);
    const BOOKS: usize = 2000;
    const SCENARIOS: usize = 100;
    println!("MODEL SIMULATION, seed {seed}. Not a hardware measurement.");

    let mut any_atomic = Tally::default();
    let mut any_step = Tally::default();
    for _ in 0..BOOKS {
        let book = random_book(&mut rng, Tier::AnyRecallOrder);
        if book.loans().len() < 2 {
            continue;
        }
        any_atomic.books += 1;
        any_atomic.loans += book.loans().len();
        any_step.books += 1;
        any_step.loans += book.loans().len();
        for _ in 0..SCENARIOS {
            let s = random_scenario(&mut rng, book.loans(), book.certificate(), 20.0, 0.3);
            any_atomic.add(misses_atomic_edf(&book.platform, book.loans(), book.certificate(), &s));
            any_step.add(misses_step_edf(&book.platform, book.loans(), book.certificate(), &s));
        }
    }

    let mut sim_together_exact = Tally::default();
    let mut sim_together_early = Tally::default();
    let mut sim_staggered = Tally::default();
    for _ in 0..BOOKS {
        let book = random_book(&mut rng, Tier::SimultaneousRecall);
        if book.loans().len() < 2 {
            continue;
        }
        for t in [&mut sim_together_exact, &mut sim_together_early, &mut sim_staggered] {
            t.books += 1;
            t.loans += book.loans().len();
        }
        let n = book.loans().len();
        for _ in 0..SCENARIOS {
            let mut s: Scenario = random_scenario(&mut rng, book.loans(), book.certificate(), 20.0, 0.3);
            sim_staggered.add(misses_step_edf(&book.platform, book.loans(), book.certificate(), &s));
            s.release_ms = vec![0.0; n];
            sim_together_early.add(misses_step_edf(&book.platform, book.loans(), book.certificate(), &s));
            s.duration_scale.iter_mut().for_each(|v| v.iter_mut().for_each(|k| *k = 1.0));
            sim_together_exact.add(misses_step_edf(&book.platform, book.loans(), book.certificate(), &s));
        }
    }

    println!("\nAdmitted at AnyRecallOrder; random recall times; steps take 30-100% of bound");
    any_atomic.print("  whole-group EDF dispatch (the rule the proof assumes)");
    any_step.print("  per-step EDF dispatch (finer, not covered by the proof)");
    println!("\nAdmitted at SimultaneousRecall only; per-step EDF dispatch");
    sim_together_exact.print("  all recalled together, steps take exactly their bound");
    sim_together_early.print("  all recalled together, steps take 30-100% of bound");
    sim_staggered.print("  random recall times, steps take 30-100% of bound");
}
