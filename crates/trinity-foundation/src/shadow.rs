//! Shadow-mode lending against recorded recovery timings (roadmap phase 3).
//!
//! Decides and logs, never acts: nothing here talks to a running program.
//!
//! Input is the CSV the instrumented Victory renderer writes
//! (`run,kind,size_class,sample,bytes,total_ns,pending,depth`). The last run
//! is held out. From the earlier runs a bound is learned for every step
//! (`kind` + `size_class`). One loan is formed per `refresh` size class: its
//! recovery is that refresh on the CPU followed by one `submit_to_proven`
//! wait on the card. That pairing is a model of a recovery, not a recorded
//! one: the renderer did not lend anything while it was timed.
//!
//! For each deadline the loans are offered to a [`LoanBook`] at the
//! any-recall-order tier, cheapest first. The admitted set's certificate is
//! then replayed with the held-out run's step times, all loans recalled
//! together, and the recoveries that finish late are counted.

use std::collections::BTreeMap;

use trinity_protocol::proof::{Certificate, Loan, LoanBook, Platform, RecoveryPath, Resource, Step, StepKind, Tier};
use trinity_protocol::{Provenance, ResourceKind};

use crate::calibrate::{quantile, split_line};

/// The roadmap's gate for this phase: the share of held-out step times a
/// bound must cover.
pub const GATE_COVERED: f64 = 0.97;
/// Fewer training samples than this and a step's bound is not called
/// measured (roadmap phase 2), so no loan is built on it.
pub const MIN_SAMPLES: usize = 30;
/// Most recall trials replayed per deadline.
const MAX_TRIALS: usize = 20_000;

const REFRESH: &str = "refresh";
const PROVEN: &str = "submit_to_proven";

#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    /// Quantile of the training samples a bound starts from; 1.0 is the largest.
    pub quantile: f64,
    /// Multiplier on top of the quantile.
    pub margin: f64,
    /// Held back from every deadline.
    pub safety_ms: f64,
    pub deadlines_ms: Vec<f64>,
}

impl Default for Options {
    fn default() -> Self {
        Self { quantile: 1.0, margin: 2.0, safety_ms: 1.0, deadlines_ms: vec![16.7, 33.3, 50.0, 100.0, 250.0, 500.0, 1000.0, 2000.0] }
    }
}

/// One step's bound and how the held-out run sat against it.
#[derive(Debug, Clone, PartialEq)]
pub struct StepBound {
    pub kind: String,
    pub size_class: String,
    pub train_samples: usize,
    pub provenance: Provenance,
    pub bound_ms: f64,
    pub median_ms: f64,
    pub tested: usize,
    pub exceeded: usize,
    pub worst_ratio: f64,
}

impl StepBound {
    pub fn covered(&self) -> f64 {
        1.0 - self.exceeded as f64 / self.tested.max(1) as f64
    }
}

/// What the book decided at one deadline, and what the replay showed.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub deadline_ms: f64,
    /// Size classes whose loans were admitted, in the order offered.
    pub admitted: Vec<String>,
    pub refused: Vec<String>,
    /// Simultaneous recalls replayed with held-out step times.
    pub trials: usize,
    /// Trials in which at least one recovery finished after its deadline.
    pub trials_with_miss: usize,
    pub recoveries: usize,
    pub late_recoveries: usize,
    /// Latest finish seen, in ms after the recall.
    pub worst_finish_ms: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub held_out_run: String,
    pub train_runs: Vec<String>,
    pub steps: Vec<StepBound>,
    pub decisions: Vec<Decision>,
}

impl Report {
    /// Held-out step times inside their bound, over every measured step.
    pub fn covered(&self) -> f64 {
        let measured = self.steps.iter().filter(|s| s.provenance == Provenance::Measured);
        let (tested, exceeded) = measured.fold((0, 0), |(t, e), s| (t + s.tested, e + s.exceeded));
        1.0 - exceeded as f64 / tested.max(1) as f64
    }

    pub fn gate_passed(&self) -> bool {
        self.covered() >= GATE_COVERED
    }
}

fn platform(safety_ms: f64) -> Platform {
    let r = |name: &str, kind| Resource { name: name.into(), kind, capacity_bytes: None };
    Platform { resources: vec![r("cpu", ResourceKind::CpuTime), r("gpu:4080", ResourceKind::GpuTime)], safety_ms }
}

type Samples = BTreeMap<(String, String), BTreeMap<String, Vec<f64>>>;

/// (kind, size class) -> run -> step times in ms, in file order; and the runs, sorted.
fn read(csv: &str) -> Result<(Samples, Vec<String>), String> {
    let mut lines = csv.lines().filter(|l| !l.trim().is_empty());
    let header = split_line(lines.next().ok_or("empty file")?);
    let column = |name: &str| header.iter().position(|h| h == name).ok_or(format!("no column '{name}'"));
    let (run_at, kind_at, class_at, ns_at) = (column("run")?, column("kind")?, column("size_class")?, column("total_ns")?);
    let mut data = Samples::new();
    let mut runs: Vec<String> = Vec::new();
    for line in lines {
        // The renderer writes plain fields: no quotes to honour, and the
        // files run to millions of rows.
        let fields: Vec<&str> = line.split(',').collect();
        let (Some(run), Some(kind), Some(class), Some(ns)) =
            (fields.get(run_at), fields.get(kind_at), fields.get(class_at), fields.get(ns_at).and_then(|v| v.parse::<f64>().ok()))
        else {
            continue;
        };
        if !runs.iter().any(|r| r == run) {
            runs.push((*run).to_owned());
        }
        data.entry(((*kind).to_owned(), (*class).to_owned())).or_default().entry((*run).to_owned()).or_default().push(ns / 1e6);
    }
    runs.sort_by(|a, b| a.parse::<f64>().unwrap_or(0.0).total_cmp(&b.parse::<f64>().unwrap_or(0.0)).then(a.cmp(b)));
    if runs.len() < 2 {
        return Err("need at least two runs to hold one out".into());
    }
    Ok((data, runs))
}

/// Replays `cert` with one observed duration per step: every loan recalled
/// at time 0, each step started no earlier than the certificate says, than
/// its loan's step before it ended, and than its resource became free.
/// Returns each loan's finish time, in the order of `loans`.
fn replay(loans: &[Loan], cert: &Certificate, actual: &dyn Fn(u64, usize) -> f64) -> Vec<f64> {
    // (certified start, loan index, step index, resource)
    let mut order: Vec<(f64, usize, usize, u16)> = Vec::new();
    for entry in &cert.entries {
        let Some(at) = loans.iter().position(|l| l.id == entry.loan) else { continue };
        let Some(path) = loans[at].paths.get(entry.path) else { continue };
        for (i, (step, start)) in path.steps.iter().zip(&entry.starts).enumerate() {
            order.push((*start, at, i, step.resource));
        }
    }
    order.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut free: BTreeMap<u16, f64> = BTreeMap::new();
    let mut finish = vec![0.0f64; loans.len()];
    for (certified, at, step, resource) in order {
        let start = certified.max(finish[at]).max(free.get(&resource).copied().unwrap_or(0.0));
        let end = start + actual(loans[at].id, step);
        finish[at] = end;
        free.insert(resource, end);
    }
    finish
}

pub fn analyse(csv: &str, options: &Options) -> Result<Report, String> {
    let (data, runs) = read(csv)?;
    let held_out_run = runs.last().expect("two runs or more").clone();
    let train_runs: Vec<String> = runs[..runs.len() - 1].to_vec();
    let empty: Vec<f64> = Vec::new();

    let mut steps = Vec::new();
    for ((kind, size_class), by_run) in &data {
        let mut train: Vec<f64> =
            by_run.iter().filter(|(run, _)| **run != held_out_run).flat_map(|(_, v)| v.iter().copied()).collect();
        if train.is_empty() {
            continue;
        }
        let test = by_run.get(&held_out_run).unwrap_or(&empty);
        let median_ms = quantile(&mut train, 0.5);
        let bound_ms = quantile(&mut train, options.quantile) * options.margin;
        steps.push(StepBound {
            kind: kind.clone(),
            size_class: size_class.clone(),
            train_samples: train.len(),
            provenance: if train.len() >= MIN_SAMPLES { Provenance::Measured } else { Provenance::Modelled },
            bound_ms,
            median_ms,
            tested: test.len(),
            exceeded: test.iter().filter(|&&v| v > bound_ms).count(),
            worst_ratio: if bound_ms > 0.0 { test.iter().fold(0.0, |w, &v| w.max(v / bound_ms)) } else { 0.0 },
        });
    }

    // The proven wait is one step for every loan: the widest measured bound
    // over its size classes, and their held-out times together.
    let measured = |s: &&StepBound| s.provenance == Provenance::Measured;
    let proven_bound = steps.iter().filter(measured).filter(|s| s.kind == PROVEN).map(|s| s.bound_ms).fold(f64::NAN, f64::max);
    let proven_test: Vec<f64> = data
        .iter()
        .filter(|((kind, _), _)| kind == PROVEN)
        .flat_map(|(_, by_run)| by_run.get(&held_out_run).unwrap_or(&empty).iter().copied())
        .collect();
    let mut classes: Vec<&StepBound> = steps.iter().filter(measured).filter(|s| s.kind == REFRESH).collect();
    classes.sort_by(|a, b| a.bound_ms.total_cmp(&b.bound_ms));

    let mut decisions = Vec::new();
    if !proven_bound.is_nan() && !proven_test.is_empty() {
        let platform = platform(options.safety_ms);
        let (cpu, card) = (platform.id("cpu").expect("named above"), platform.id("gpu:4080").expect("named above"));
        for &deadline_ms in &options.deadlines_ms {
            let mut book = LoanBook::new(platform.clone(), Tier::AnyRecallOrder);
            let (mut admitted, mut refused) = (Vec::new(), Vec::new());
            // Loan id -> held-out refresh times of its size class.
            let mut refresh_test: BTreeMap<u64, &Vec<f64>> = BTreeMap::new();
            for (id, class) in classes.iter().enumerate() {
                let loan = Loan {
                    id: id as u64,
                    version: 1,
                    deadline_ms,
                    paths: vec![RecoveryPath {
                        steps: vec![
                            Step { resource: cpu, kind: StepKind::Transfer, bound_ms: class.bound_ms },
                            Step { resource: card, kind: StepKind::Sync, bound_ms: proven_bound },
                        ],
                        backing: vec![],
                    }],
                };
                let test = data[&(REFRESH.to_owned(), class.size_class.clone())].get(&held_out_run).unwrap_or(&empty);
                if !test.is_empty() && book.admit(loan).is_ok() {
                    admitted.push(class.size_class.clone());
                    refresh_test.insert(id as u64, test);
                } else {
                    refused.push(class.size_class.clone());
                }
            }
            let loans = book.loans().to_vec();
            let trials = if loans.is_empty() {
                0
            } else {
                refresh_test.values().map(|v| v.len()).min().unwrap_or(0).min(proven_test.len() / loans.len()).min(MAX_TRIALS)
            };
            let mut d = Decision {
                deadline_ms,
                admitted,
                refused,
                trials,
                trials_with_miss: 0,
                recoveries: trials * loans.len(),
                late_recoveries: 0,
                worst_finish_ms: 0.0,
            };
            for trial in 0..trials {
                // Samples spread over the whole held-out run, not its start.
                let finish = replay(&loans, book.certificate(), &|loan, step| {
                    if step == 0 {
                        let v = refresh_test[&loan];
                        v[trial * v.len() / trials]
                    } else {
                        let at = loans.iter().position(|l| l.id == loan).unwrap_or(0);
                        proven_test[(trial * loans.len() + at) * proven_test.len() / (trials * loans.len())]
                    }
                });
                let late = finish.iter().filter(|&&f| f > deadline_ms).count();
                d.late_recoveries += late;
                d.trials_with_miss += usize::from(late > 0);
                d.worst_finish_ms = finish.iter().fold(d.worst_finish_ms, |w, &f| w.max(f));
            }
            decisions.push(d);
        }
    }
    Ok(Report { held_out_run, train_runs, steps, decisions })
}

pub fn print(path: &str, options: &Options, r: &Report) {
    println!("source: {path}");
    println!(
        "mode: shadow (decide and log, never act); bounds from runs {:?}, run {} held out; bound = quantile {} x {}; safety {} ms",
        r.train_runs, r.held_out_run, options.quantile, options.margin, options.safety_ms
    );
    println!();
    println!("{:<18} {:<8} {:>9} {:<9} {:>10} {:>10} {:>9} {:>9} {:>9} {:>11}", "step", "size", "trained", "source", "bound ms", "median ms", "tested", "exceeded", "covered%", "worst/bound");
    for s in &r.steps {
        println!(
            "{:<18} {:<8} {:>9} {:<9} {:>10.3} {:>10.4} {:>9} {:>9} {:>9.3} {:>11.2}",
            s.kind,
            s.size_class,
            s.train_samples,
            if s.provenance == Provenance::Measured { "measured" } else { "too few" },
            s.bound_ms,
            s.median_ms,
            s.tested,
            s.exceeded,
            100.0 * s.covered(),
            s.worst_ratio
        );
    }
    println!();
    println!(
        "gate (phase 3): bounds cover at least {:.0}% of held-out step times: {:.3}% -> {}",
        100.0 * GATE_COVERED,
        100.0 * r.covered(),
        if r.gate_passed() { "PASSED" } else { "FAILED" }
    );
    println!();
    println!("loans: one per refresh size class; recovery = refresh (cpu) then submit_to_proven (card). Modelled pairing, not a recorded recovery.");
    println!("{:>11} {:<34} {:<26} {:>7} {:>10} {:>11} {:>15}", "deadline ms", "admitted", "refused", "trials", "with miss", "late/recov.", "worst finish ms");
    for d in &r.decisions {
        println!(
            "{:>11.1} {:<34} {:<26} {:>7} {:>10} {:>11} {:>15.2}",
            d.deadline_ms,
            if d.admitted.is_empty() { "-".to_owned() } else { d.admitted.join(" ") },
            if d.refused.is_empty() { "-".to_owned() } else { d.refused.join(" ") },
            d.trials,
            d.trials_with_miss,
            format!("{}/{}", d.late_recoveries, d.recoveries),
            d.worst_finish_ms
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three runs; refresh of two sizes and the proven wait, 40 samples each.
    fn csv(held_out_refresh_ns: u64) -> String {
        let mut csv = String::from("run,kind,size_class,sample,bytes,total_ns,pending,depth\n");
        for run in 1..=3 {
            for sample in 0..40u64 {
                let small = if run == 3 { held_out_refresh_ns } else { 1_000_000 + sample * 1000 };
                csv += &format!("{run},refresh,le64K,{sample},65536,{small},0,0\n");
                csv += &format!("{run},refresh,le1M,{sample},1048576,{},0,0\n", 4_000_000 + sample * 1000);
                csv += &format!("{run},submit_to_proven,0,{sample},0,{},1,1\n", 10_000_000 + sample * 1000);
            }
            csv += &format!("{run},copy_back,le4K,0,4096,5000,0,0\n");
        }
        csv
    }

    #[test]
    fn bounds_come_from_the_earlier_runs_and_few_samples_are_not_measured() {
        let r = analyse(&csv(1_000_000), &Options::default()).unwrap();
        assert_eq!((r.held_out_run.as_str(), r.train_runs.len()), ("3", 2));
        let step = |kind: &str, class: &str| r.steps.iter().find(|s| s.kind == kind && s.size_class == class).unwrap();
        let small = step("refresh", "le64K");
        assert_eq!((small.train_samples, small.tested, small.exceeded), (80, 40, 0));
        assert!((small.bound_ms - 2.0 * 1.039).abs() < 1e-9);
        assert_eq!(small.provenance, Provenance::Measured);
        assert_eq!(step("copy_back", "le4K").provenance, Provenance::Modelled);
        assert!(r.gate_passed());
    }

    #[test]
    fn a_deadline_too_short_for_the_bounds_admits_nothing() {
        let options = Options { deadlines_ms: vec![5.0, 1000.0], ..Options::default() };
        let r = analyse(&csv(1_000_000), &options).unwrap();
        // The proven wait alone is bounded at 20 ms.
        assert!(r.decisions[0].admitted.is_empty());
        assert_eq!(r.decisions[0].refused, ["le64K", "le1M"]);
        assert_eq!((r.decisions[0].trials, r.decisions[0].late_recoveries), (0, 0));
        assert_eq!(r.decisions[1].admitted, ["le64K", "le1M"]);
        assert_eq!(r.decisions[1].trials, 20);
        assert_eq!(r.decisions[1].late_recoveries, 0);
        assert!(r.decisions[1].worst_finish_ms < 1000.0);
    }

    #[test]
    fn a_held_out_run_slower_than_its_bound_fails_the_gate_and_is_late() {
        // 200 ms refreshes against a bound of about 2 ms.
        let options = Options { deadlines_ms: vec![100.0], ..Options::default() };
        let r = analyse(&csv(200_000_000), &options).unwrap();
        let small = r.steps.iter().find(|s| s.kind == "refresh" && s.size_class == "le64K").unwrap();
        assert_eq!(small.exceeded, 40);
        assert!(!r.gate_passed());
        let d = &r.decisions[0];
        assert_eq!(d.admitted.len(), 2);
        assert_eq!(d.trials_with_miss, d.trials);
        assert!(d.late_recoveries >= d.trials);
    }

    #[test]
    fn replay_never_starts_a_step_before_its_certified_start() {
        let p = platform(0.0);
        let path = |ms| RecoveryPath {
            steps: vec![Step { resource: 0, kind: StepKind::Transfer, bound_ms: ms }, Step { resource: 1, kind: StepKind::Sync, bound_ms: ms }],
            backing: vec![],
        };
        let mut book = LoanBook::new(p, Tier::AnyRecallOrder);
        book.admit(Loan { id: 7, version: 1, deadline_ms: 100.0, paths: vec![path(10.0)] }).unwrap();
        book.admit(Loan { id: 8, version: 1, deadline_ms: 100.0, paths: vec![path(10.0)] }).unwrap();
        // Every step takes 1 ms: finishes follow the certified starts.
        let quick = replay(book.loans(), book.certificate(), &|_, _| 1.0);
        let certified: Vec<f64> = book.loans().iter().map(|l| book.certificate().entries.iter().find(|e| e.loan == l.id).unwrap().starts[1] + 1.0).collect();
        assert_eq!(quick, certified);
        // Steps at their bound: nobody later than the bounds allow.
        let slow = replay(book.loans(), book.certificate(), &|_, _| 10.0);
        assert!(slow.iter().all(|&f| f <= 40.0 + 1e-9));
    }

    #[test]
    fn one_run_is_not_enough() {
        assert!(analyse("run,kind,size_class,sample,bytes,total_ns,pending,depth\n1,refresh,le4K,0,1,5,0,0\n", &Options::default()).is_err());
    }
}
