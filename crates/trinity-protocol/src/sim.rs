//! Model simulation used to attack the guarantees in [`crate::proof`].
//!
//! This is arithmetic on the model, not a measurement of any hardware.
//! It answers one question: given loans the admission test accepted, can
//! some pattern of recall times and step durations still miss a deadline?

use crate::proof::{group_of, Certificate, Loan, Platform, RecoveryPath};

const EPS: f64 = 1e-9;

/// Deterministic generator so every run is reproducible from its seed.
#[derive(Debug, Clone)]
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// One recall scenario: when each loan is recalled and how long each step
/// really takes, as a fraction of its bound (at most 1).
#[derive(Debug, Clone)]
pub struct Scenario {
    pub release_ms: Vec<f64>,
    pub duration_scale: Vec<Vec<f64>>,
}

fn chosen<'a>(loans: &'a [Loan], cert: &Certificate) -> Vec<(&'a Loan, &'a RecoveryPath)> {
    loans
        .iter()
        .map(|l| {
            let entry = cert.entries.iter().find(|e| e.loan == l.id).expect("verified certificate");
            (l, &l.paths[entry.path])
        })
        .collect()
}

pub fn random_scenario(rng: &mut Rng, loans: &[Loan], cert: &Certificate, spread_ms: f64, min_scale: f64) -> Scenario {
    let chosen = chosen(loans, cert);
    Scenario {
        release_ms: chosen.iter().map(|_| rng.range(0.0, spread_ms)).collect(),
        duration_scale: chosen
            .iter()
            .map(|(_, p)| p.steps.iter().map(|_| rng.range(min_scale, 1.0)).collect())
            .collect(),
    }
}

/// Dispatch rule assumed by `Tier::AnyRecallOrder`: each recovery holds its
/// whole resource group from start to finish; within a group the waiting
/// recovery with the earliest absolute deadline goes next; never idle while
/// one is waiting. Returns the number of missed deadlines.
pub fn misses_atomic_edf(platform: &Platform, loans: &[Loan], cert: &Certificate, s: &Scenario) -> usize {
    let chosen = chosen(loans, cert);
    let groups = group_of(platform, &chosen);
    let mut done = vec![false; chosen.len()];
    let mut misses = 0;
    let mut group_ids = groups.clone();
    group_ids.sort_unstable();
    group_ids.dedup();
    for g in group_ids {
        let members: Vec<usize> = (0..chosen.len()).filter(|&i| groups[i] == g).collect();
        let mut clock = 0.0f64;
        loop {
            let waiting: Vec<usize> = members.iter().copied().filter(|&i| !done[i]).collect();
            if waiting.is_empty() {
                break;
            }
            let ready = waiting.iter().copied().filter(|&i| s.release_ms[i] <= clock + EPS);
            let abs = |i: usize| s.release_ms[i] + chosen[i].0.deadline_ms - platform.safety_ms;
            match ready.min_by(|&a, &b| abs(a).total_cmp(&abs(b))) {
                Some(i) => {
                    let work: f64 =
                        chosen[i].1.steps.iter().zip(&s.duration_scale[i]).map(|(st, k)| st.bound_ms * k).sum();
                    clock += work;
                    done[i] = true;
                    if clock > abs(i) + EPS {
                        misses += 1;
                    }
                }
                None => {
                    clock = waiting.iter().map(|&i| s.release_ms[i]).fold(f64::INFINITY, f64::min);
                }
            }
        }
    }
    misses
}

/// A finer dispatch rule: resources are held one step at a time, and each
/// free resource takes the ready step with the earliest absolute deadline.
/// This is what a simultaneous-recall certificate tempts you to run, and
/// it has no guarantee once recalls are staggered or steps finish early.
pub fn misses_step_edf(platform: &Platform, loans: &[Loan], cert: &Certificate, s: &Scenario) -> usize {
    let chosen = chosen(loans, cert);
    let n = chosen.len();
    let mut next = vec![0usize; n];
    let mut ready_at = s.release_ms.clone();
    let mut free_at = vec![0.0f64; platform.resources.len()];
    let mut finish = vec![0.0f64; n];
    let mut clock = 0.0f64;
    let abs = |i: usize| s.release_ms[i] + chosen[i].0.deadline_ms - platform.safety_ms;
    loop {
        let mut started = true;
        while started {
            started = false;
            for r in 0..free_at.len() {
                if free_at[r] > clock + EPS {
                    continue;
                }
                let pick = (0..n)
                    .filter(|&i| {
                        chosen[i].1.steps.get(next[i]).is_some_and(|st| st.resource as usize == r)
                            && ready_at[i] <= clock + EPS
                    })
                    .min_by(|&a, &b| abs(a).total_cmp(&abs(b)));
                if let Some(i) = pick {
                    let end = clock + chosen[i].1.steps[next[i]].bound_ms * s.duration_scale[i][next[i]];
                    free_at[r] = end;
                    ready_at[i] = end;
                    finish[i] = end;
                    next[i] += 1;
                    started = true;
                }
            }
        }
        let unfinished = (0..n).filter(|&i| next[i] < chosen[i].1.steps.len());
        let wake = unfinished
            .map(|i| ready_at[i].max(free_at[chosen[i].1.steps[next[i]].resource as usize]))
            .fold(f64::INFINITY, f64::min);
        if !wake.is_finite() {
            break;
        }
        clock = wake.max(clock);
    }
    (0..n).filter(|&i| !chosen[i].1.steps.is_empty() && finish[i] > abs(i) + EPS).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proof::tests::platform;
    use crate::proof::{verify, LoanBook, Step, StepKind, Tier};

    /// Random loan sets shaped like the target PC: re-upload over the 4080
    /// link, regenerate on the CPU, or regenerate on the RX 580 and copy.
    pub(crate) fn random_book(rng: &mut Rng, required: Tier) -> LoanBook {
        let p = platform(0.0);
        let id = |n: &str| p.id(n).unwrap();
        let mut book = LoanBook::new(p.clone(), required);
        for loan_id in 0..(2 + rng.below(6)) as u64 {
            let mut paths = Vec::new();
            for _ in 0..1 + rng.below(3) {
                let ms = |rng: &mut Rng| rng.range(0.2, 4.0);
                let step = |resource, kind, bound_ms| Step { resource, kind, bound_ms };
                let steps = match rng.below(4) {
                    0 => vec![step(id("link:4080"), StepKind::Transfer, ms(rng)), step(id("gpu:4080"), StepKind::Sync, ms(rng) * 0.2)],
                    1 => vec![step(id("cpu"), StepKind::Compute, ms(rng)), step(id("link:4080"), StepKind::Transfer, ms(rng))],
                    2 => vec![step(id("gpu:580"), StepKind::Compute, ms(rng)), step(id("link:580"), StepKind::Transfer, ms(rng))],
                    _ => vec![step(id("gpu:4080"), StepKind::Compute, ms(rng))],
                };
                paths.push(RecoveryPath { steps, backing: vec![] });
            }
            let _ = book.admit(Loan { id: loan_id, version: 1, deadline_ms: rng.range(3.0, 16.0), paths });
        }
        book
    }

    #[test]
    fn any_order_tier_never_misses_under_atomic_edf() {
        let mut rng = Rng(0x5EED_1234_ABCD_0001);
        let (mut books, mut scenarios) = (0, 0);
        for _ in 0..400 {
            let book = random_book(&mut rng, Tier::AnyRecallOrder);
            if book.loans().len() < 2 {
                continue;
            }
            assert_eq!(verify(&book.platform, book.loans(), book.certificate()), Ok(Tier::AnyRecallOrder));
            books += 1;
            for _ in 0..50 {
                let s = random_scenario(&mut rng, book.loans(), book.certificate(), 20.0, 0.3);
                assert_eq!(misses_atomic_edf(&book.platform, book.loans(), book.certificate(), &s), 0);
                scenarios += 1;
            }
        }
        assert!(books > 100 && scenarios > 5000, "too few cases exercised: {books} books");
    }

    #[test]
    fn simultaneous_tier_can_miss_when_recalls_are_staggered() {
        // The hand-built case from proof.rs, driven through the simulator.
        let p = platform(0.0);
        let gpu = p.id("gpu:4080").unwrap();
        let on = |ms| RecoveryPath { steps: vec![Step { resource: gpu, kind: StepKind::Compute, bound_ms: ms }], backing: vec![] };
        let mut book = LoanBook::new(p, Tier::SimultaneousRecall);
        book.admit(Loan { id: 1, version: 1, deadline_ms: 3.0, paths: vec![on(1.0)] }).unwrap();
        book.admit(Loan { id: 2, version: 1, deadline_ms: 10.0, paths: vec![on(4.0)] }).unwrap();
        let full = vec![vec![1.0], vec![1.0]];
        let together = Scenario { release_ms: vec![0.0, 0.0], duration_scale: full.clone() };
        assert_eq!(misses_step_edf(&book.platform, book.loans(), book.certificate(), &together), 0);
        // The long recovery is recalled first; the short one arrives 0.5 ms later.
        let staggered = Scenario { release_ms: vec![0.5, 0.0], duration_scale: full };
        assert_eq!(misses_step_edf(&book.platform, book.loans(), book.certificate(), &staggered), 1);
        assert_eq!(misses_atomic_edf(&book.platform, book.loans(), book.certificate(), &staggered), 1);
    }
}
