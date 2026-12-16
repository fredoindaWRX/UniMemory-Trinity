//! Proof-carrying resource loans.
//!
//! Every outstanding loan names one or more *recovery paths*: chains of
//! non-preemptible steps over named resources (a GPU, a bus link, the CPU).
//! The set of loans is admitted only together with a [`Certificate`]: a
//! concrete schedule in which every recovery finishes before its deadline
//! when all lenders recall at the same instant.
//!
//! The planner that finds a certificate is a bounded heuristic search and
//! may fail on sets that are in fact feasible. The [`verify`] function is
//! small and independent of it, so a wrong planner can refuse too much but
//! cannot get an infeasible set admitted.
//!
//! Two guarantee tiers, both conditional on every step finishing within
//! its stated bound:
//!
//! * [`Tier::SimultaneousRecall`]: the certificate itself. Holds if all
//!   recalls arrive together and steps are dispatched as scheduled.
//! * [`Tier::AnyRecallOrder`]: holds for any recall times, provided each
//!   recovery holds its whole resource group for its whole duration and
//!   groups are dispatched non-preemptively, earliest deadline first.
//!   Checked with the classic blocking-term test for non-preemptive EDF.

use serde::{Deserialize, Serialize};

use crate::{ProtocolVersion, ResourceKind, PROTOCOL_VERSION};

pub type ResourceId = u16;

const EPS: f64 = 1e-9;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Resource {
    pub name: String,
    pub kind: ResourceKind,
    /// Set for memory pools that can park backing copies.
    pub capacity_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Platform {
    pub resources: Vec<Resource>,
    /// Subtracted from every deadline before checking.
    pub safety_ms: f64,
}

impl Platform {
    pub fn id(&self, name: &str) -> Option<ResourceId> {
        self.resources.iter().position(|r| r.name == name).map(|i| i as ResourceId)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Compute,
    Transfer,
    /// Waiting on a fence or other completion signal.
    Sync,
}

/// One non-preemptible piece of recovery work.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub resource: ResourceId,
    pub kind: StepKind,
    /// Upper bound on duration. The guarantees are only as good as this.
    pub bound_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backing {
    pub resource: ResourceId,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecoveryPath {
    pub steps: Vec<Step>,
    /// Memory held for the life of the loan so this path stays possible.
    pub backing: Vec<Backing>,
}

impl RecoveryPath {
    pub fn total_ms(&self) -> f64 {
        self.steps.iter().map(|s| s.bound_ms).sum()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Loan {
    pub id: u64,
    /// Version of the lent content. A certificate covers exactly one version.
    pub version: u64,
    /// Time allowed from recall to fully restored.
    pub deadline_ms: f64,
    /// Alternatives; the certificate picks one.
    pub paths: Vec<RecoveryPath>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub loan: u64,
    pub version: u64,
    pub path: usize,
    /// Start time of each step, measured from the simultaneous recall.
    pub starts: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Certificate {
    pub protocol: ProtocolVersion,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    SimultaneousRecall,
    AnyRecallOrder,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyError {
    Protocol,
    /// Entries and loans are not the same set, or a version differs.
    Coverage { loan: u64 },
    Malformed { loan: u64 },
    Precedence { loan: u64, step: usize },
    Deadline { loan: u64, finish_ms: f64 },
    Overlap { resource: ResourceId, first: u64, second: u64 },
    Capacity { resource: ResourceId },
}

/// Check a certificate against the loans it claims to cover. Returns the
/// strongest tier that holds.
pub fn verify(platform: &Platform, loans: &[Loan], cert: &Certificate) -> Result<Tier, VerifyError> {
    if !PROTOCOL_VERSION.can_read(cert.protocol) || !platform.safety_ms.is_finite() || platform.safety_ms < 0.0 {
        return Err(VerifyError::Protocol);
    }
    if let Some(extra) = cert.entries.iter().find(|e| {
        cert.entries.iter().filter(|o| o.loan == e.loan).count() != 1 || !loans.iter().any(|l| l.id == e.loan)
    }) {
        return Err(VerifyError::Coverage { loan: extra.loan });
    }
    let mut busy: Vec<Vec<(f64, f64, u64)>> = vec![Vec::new(); platform.resources.len()];
    let mut parked = vec![0u64; platform.resources.len()];
    let mut chosen = Vec::with_capacity(loans.len());
    for loan in loans {
        let entry = cert
            .entries
            .iter()
            .find(|e| e.loan == loan.id && e.version == loan.version)
            .ok_or(VerifyError::Coverage { loan: loan.id })?;
        let malformed = VerifyError::Malformed { loan: loan.id };
        let path = loan.paths.get(entry.path).ok_or(malformed.clone())?;
        if entry.starts.len() != path.steps.len() || !loan.deadline_ms.is_finite() {
            return Err(malformed);
        }
        let mut clock = 0.0;
        for (i, (step, &start)) in path.steps.iter().zip(&entry.starts).enumerate() {
            let slot = busy.get_mut(step.resource as usize).ok_or(malformed.clone())?;
            if !(step.bound_ms.is_finite() && step.bound_ms >= 0.0 && start.is_finite() && start >= 0.0) {
                return Err(malformed);
            }
            if start + EPS < clock {
                return Err(VerifyError::Precedence { loan: loan.id, step: i });
            }
            clock = start + step.bound_ms;
            slot.push((start, clock, loan.id));
        }
        if clock > loan.deadline_ms - platform.safety_ms + EPS {
            return Err(VerifyError::Deadline { loan: loan.id, finish_ms: clock });
        }
        for b in &path.backing {
            let used = parked.get_mut(b.resource as usize).ok_or(malformed.clone())?;
            *used = used.saturating_add(b.bytes);
        }
        chosen.push((loan, path));
    }
    for (r, slot) in busy.iter_mut().enumerate() {
        slot.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        for pair in slot.windows(2) {
            if pair[1].0 + EPS < pair[0].1 {
                return Err(VerifyError::Overlap { resource: r as ResourceId, first: pair[0].2, second: pair[1].2 });
            }
        }
        if parked[r] > 0 && platform.resources[r].capacity_bytes.is_none_or(|cap| parked[r] > cap) {
            return Err(VerifyError::Capacity { resource: r as ResourceId });
        }
    }
    Ok(if any_recall_order_holds(platform, &chosen) { Tier::AnyRecallOrder } else { Tier::SimultaneousRecall })
}

/// Resources that share any loan are merged into one group, and each group
/// is treated as a single non-preemptible server. For one-shot jobs with
/// cost `C` and relative deadline `D` under non-preemptive EDF, every job
/// meets its deadline for any release times if, for each job `j`:
///
/// `sum(C_i : D_i <= D_j) + max(C_i : D_i > D_j) <= D_j`
///
/// (Jeffay, Stanat and Martel 1991 give the periodic form; the one-shot
/// case follows the same busy-interval argument.) Requires that a loan is
/// not re-admitted until its previous recovery deadline has passed.
pub fn any_recall_order_holds(platform: &Platform, chosen: &[(&Loan, &RecoveryPath)]) -> bool {
    let groups = group_of(platform, chosen);
    chosen.iter().enumerate().all(|(j, (loan_j, path_j))| {
        if path_j.steps.is_empty() {
            return true;
        }
        let d_j = loan_j.deadline_ms - platform.safety_ms;
        let (mut demand, mut blocking) = (0.0f64, 0.0f64);
        for (i, (loan_i, path_i)) in chosen.iter().enumerate() {
            if groups[i] != groups[j] || path_i.steps.is_empty() {
                continue;
            }
            let c = path_i.total_ms();
            if loan_i.deadline_ms - platform.safety_ms <= d_j {
                demand += c;
            } else {
                blocking = blocking.max(c);
            }
        }
        demand + blocking <= d_j + EPS
    })
}

/// Group index per chosen loan: loans whose paths share a resource, directly
/// or through other loans, get the same index.
pub fn group_of(platform: &Platform, chosen: &[(&Loan, &RecoveryPath)]) -> Vec<usize> {
    let mut parent: Vec<usize> = (0..platform.resources.len()).collect();
    fn find(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    for (_, path) in chosen {
        for pair in path.steps.windows(2) {
            let (a, b) = (find(&mut parent, pair[0].resource as usize), find(&mut parent, pair[1].resource as usize));
            parent[a] = b;
        }
    }
    chosen
        .iter()
        .enumerate()
        .map(|(i, (_, path))| match path.steps.first() {
            Some(s) => find(&mut parent, s.resource as usize),
            // No recovery work: its own group, never competing.
            None => platform.resources.len() + i,
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    DuplicateId,
    InvalidLoan,
    /// No certificate found at the required tier within the search budget.
    /// The set may still be feasible.
    NoCertificate,
}

/// Search for a certificate at `required` tier or better. Loans are placed
/// earliest deadline first; each step starts as soon as its resource and
/// the previous step allow. Alternatives are tried depth-first.
pub fn plan(platform: &Platform, loans: &[Loan], required: Tier) -> Option<Certificate> {
    const NODE_BUDGET: usize = 50_000;
    let mut order: Vec<&Loan> = loans.iter().collect();
    order.sort_by(|a, b| a.deadline_ms.total_cmp(&b.deadline_ms).then(a.id.cmp(&b.id)));
    let mut entries = Vec::with_capacity(loans.len());
    let mut free = vec![0.0f64; platform.resources.len()];
    let mut budget = NODE_BUDGET;

    fn place(
        platform: &Platform,
        all: &[Loan],
        order: &[&Loan],
        required: Tier,
        free: &mut Vec<f64>,
        entries: &mut Vec<Entry>,
        budget: &mut usize,
    ) -> bool {
        let Some((loan, rest)) = order.split_first() else {
            let cert = Certificate { protocol: PROTOCOL_VERSION, entries: entries.clone() };
            return verify(platform, all, &cert).is_ok_and(|tier| tier >= required);
        };
        for (index, path) in loan.paths.iter().enumerate() {
            if *budget == 0 {
                return false;
            }
            *budget -= 1;
            let saved = free.clone();
            let mut clock = 0.0f64;
            let mut starts = Vec::with_capacity(path.steps.len());
            let mut ok = true;
            for step in &path.steps {
                let Some(slot) = free.get_mut(step.resource as usize) else {
                    ok = false;
                    break;
                };
                let start = clock.max(*slot);
                clock = start + step.bound_ms;
                *slot = clock;
                starts.push(start);
            }
            if ok && clock <= loan.deadline_ms - platform.safety_ms + EPS {
                entries.push(Entry { loan: loan.id, version: loan.version, path: index, starts });
                if place(platform, all, rest, required, free, entries, budget) {
                    return true;
                }
                entries.pop();
            }
            *free = saved;
        }
        false
    }

    place(platform, loans, &order, required, &mut free, &mut entries, &mut budget)
        .then(|| Certificate { protocol: PROTOCOL_VERSION, entries })
}

/// The admitted loans plus the certificate that justifies them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoanBook {
    pub platform: Platform,
    pub required: Tier,
    loans: Vec<Loan>,
    certificate: Certificate,
}

impl LoanBook {
    pub fn new(platform: Platform, required: Tier) -> Self {
        Self { platform, required, loans: Vec::new(), certificate: Certificate { protocol: PROTOCOL_VERSION, entries: Vec::new() } }
    }

    pub fn loans(&self) -> &[Loan] {
        &self.loans
    }

    pub fn certificate(&self) -> &Certificate {
        &self.certificate
    }

    /// Admit `loan` only if a certificate exists for it together with every
    /// loan already outstanding. Existing loans may be moved to other paths.
    pub fn admit(&mut self, loan: Loan) -> Result<Tier, Refusal> {
        if self.loans.iter().any(|l| l.id == loan.id) {
            return Err(Refusal::DuplicateId);
        }
        if loan.paths.is_empty() || !(loan.deadline_ms.is_finite() && loan.deadline_ms > 0.0) {
            return Err(Refusal::InvalidLoan);
        }
        let mut candidate = self.loans.clone();
        candidate.push(loan);
        let cert = plan(&self.platform, &candidate, self.required).ok_or(Refusal::NoCertificate)?;
        let tier = verify(&self.platform, &candidate, &cert).map_err(|_| Refusal::NoCertificate)?;
        self.loans = candidate;
        self.certificate = cert;
        Ok(tier)
    }

    /// Returning a loan removes its obligation. Any subset of a certified
    /// set is still certified, at the same tier or better.
    pub fn settle(&mut self, id: u64) -> bool {
        let before = self.loans.len();
        self.loans.retain(|l| l.id != id);
        self.certificate.entries.retain(|e| e.loan != id);
        self.loans.len() != before
    }

    pub fn check(&self) -> Result<Tier, VerifyError> {
        verify(&self.platform, &self.loans, &self.certificate)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The target PC as a recovery platform. Link names are per adapter:
    /// each discrete GPU has its own PCIe link.
    pub(crate) fn platform(safety_ms: f64) -> Platform {
        let r = |name: &str, kind, capacity_bytes| Resource { name: name.into(), kind, capacity_bytes };
        Platform {
            resources: vec![
                r("cpu", ResourceKind::CpuTime, None),
                r("gpu:4080", ResourceKind::GpuTime, None),
                r("link:4080", ResourceKind::LinkBandwidth, None),
                r("gpu:580", ResourceKind::GpuTime, None),
                r("link:580", ResourceKind::LinkBandwidth, None),
                r("ram", ResourceKind::SystemMemory, Some(1 << 30)),
            ],
            safety_ms,
        }
    }

    fn step(p: &Platform, name: &str, kind: StepKind, ms: f64) -> Step {
        Step { resource: p.id(name).unwrap(), kind, bound_ms: ms }
    }

    fn on_4080(p: &Platform, ms: f64) -> RecoveryPath {
        RecoveryPath { steps: vec![step(p, "gpu:4080", StepKind::Compute, ms)], backing: vec![] }
    }

    fn loan(id: u64, deadline_ms: f64, paths: Vec<RecoveryPath>) -> Loan {
        Loan { id, version: 1, deadline_ms, paths }
    }

    #[test]
    fn three_borrowers_six_ms_window() {
        // A 2 ms and B 3 ms fit a 6 ms window with 1 ms held back; C does not.
        let p = platform(1.0);
        let mut book = LoanBook::new(p.clone(), Tier::SimultaneousRecall);
        assert!(book.admit(loan(1, 6.0, vec![on_4080(&p, 2.0)])).is_ok());
        assert!(book.admit(loan(2, 6.0, vec![on_4080(&p, 3.0)])).is_ok());
        assert_eq!(book.admit(loan(3, 6.0, vec![on_4080(&p, 2.0)])), Err(Refusal::NoCertificate));
        assert_eq!(book.loans().len(), 2);
        assert!(book.check().is_ok());
    }

    #[test]
    fn alternative_path_on_second_gpu_admits_the_third() {
        let p = platform(1.0);
        let mut book = LoanBook::new(p.clone(), Tier::SimultaneousRecall);
        book.admit(loan(1, 6.0, vec![on_4080(&p, 2.0)])).unwrap();
        book.admit(loan(2, 6.0, vec![on_4080(&p, 3.0)])).unwrap();
        // C can also be rebuilt on the RX 580 and copied out over its own link.
        let via_580 = RecoveryPath {
            steps: vec![step(&p, "gpu:580", StepKind::Compute, 3.0), step(&p, "link:580", StepKind::Transfer, 1.5)],
            backing: vec![],
        };
        assert!(book.admit(loan(3, 6.0, vec![on_4080(&p, 2.0), via_580])).is_ok());
        let entry = book.certificate().entries.iter().find(|e| e.loan == 3).unwrap();
        assert_eq!(entry.path, 1);
    }

    #[test]
    fn shared_link_makes_alternative_paths_collide() {
        // If the 580 path must finish with a copy onto the 4080, the copy
        // competes with work already queued there.
        let p = platform(1.0);
        let mut book = LoanBook::new(p.clone(), Tier::SimultaneousRecall);
        book.admit(loan(1, 6.0, vec![on_4080(&p, 2.0)])).unwrap();
        book.admit(loan(2, 6.0, vec![on_4080(&p, 3.0)])).unwrap();
        let via_580_then_4080 = RecoveryPath {
            steps: vec![
                step(&p, "gpu:580", StepKind::Compute, 2.0),
                step(&p, "link:580", StepKind::Transfer, 1.0),
                step(&p, "gpu:4080", StepKind::Sync, 0.5),
            ],
            backing: vec![],
        };
        assert_eq!(book.admit(loan(3, 6.0, vec![via_580_then_4080])), Err(Refusal::NoCertificate));
    }

    #[test]
    fn verifier_rejects_tampered_certificates() {
        let p = platform(0.0);
        let loans = vec![loan(1, 6.0, vec![on_4080(&p, 2.0)]), loan(2, 6.0, vec![on_4080(&p, 3.0)])];
        let good = plan(&p, &loans, Tier::SimultaneousRecall).unwrap();
        assert!(verify(&p, &loans, &good).is_ok());

        let mut overlap = good.clone();
        overlap.entries.iter_mut().for_each(|e| e.starts[0] = 0.0);
        assert!(matches!(verify(&p, &loans, &overlap), Err(VerifyError::Overlap { .. })));

        let mut late = good.clone();
        late.entries[0].starts[0] = 5.0;
        assert!(matches!(verify(&p, &loans, &late), Err(VerifyError::Deadline { .. })));

        let mut missing = good.clone();
        missing.entries.pop();
        assert!(matches!(verify(&p, &loans, &missing), Err(VerifyError::Coverage { .. })));

        let mut duplicated = good.clone();
        duplicated.entries.push(good.entries[0].clone());
        assert!(matches!(verify(&p, &loans, &duplicated), Err(VerifyError::Coverage { .. })));

        let mut wrong_path = good.clone();
        wrong_path.entries[0].path = 9;
        assert!(matches!(verify(&p, &loans, &wrong_path), Err(VerifyError::Malformed { .. })));

        let mut nan = good.clone();
        nan.entries[0].starts[0] = f64::NAN;
        assert!(matches!(verify(&p, &loans, &nan), Err(VerifyError::Malformed { .. })));

        let mut foreign = good.clone();
        foreign.protocol.major += 1;
        assert_eq!(verify(&p, &loans, &foreign), Err(VerifyError::Protocol));
    }

    #[test]
    fn step_order_inside_a_path_is_enforced() {
        let p = platform(0.0);
        let path = RecoveryPath {
            steps: vec![step(&p, "cpu", StepKind::Compute, 2.0), step(&p, "link:4080", StepKind::Transfer, 1.0)],
            backing: vec![],
        };
        let loans = vec![loan(1, 6.0, vec![path])];
        let cert = Certificate {
            protocol: PROTOCOL_VERSION,
            entries: vec![Entry { loan: 1, version: 1, path: 0, starts: vec![0.0, 1.0] }],
        };
        assert_eq!(verify(&p, &loans, &cert), Err(VerifyError::Precedence { loan: 1, step: 1 }));
    }

    #[test]
    fn certificate_is_bound_to_content_version() {
        let p = platform(0.0);
        let mut loans = vec![loan(1, 6.0, vec![on_4080(&p, 2.0)])];
        let cert = plan(&p, &loans, Tier::SimultaneousRecall).unwrap();
        loans[0].version = 2;
        assert_eq!(verify(&p, &loans, &cert), Err(VerifyError::Coverage { loan: 1 }));
    }

    #[test]
    fn backing_memory_is_capped() {
        let p = platform(0.0);
        let ram = p.id("ram").unwrap();
        let parked = |bytes| RecoveryPath {
            steps: vec![step(&p, "link:4080", StepKind::Transfer, 1.0)],
            backing: vec![Backing { resource: ram, bytes }],
        };
        let mut book = LoanBook::new(p.clone(), Tier::SimultaneousRecall);
        book.admit(loan(1, 10.0, vec![parked(700 << 20)])).unwrap();
        assert_eq!(book.admit(loan(2, 10.0, vec![parked(700 << 20)])), Err(Refusal::NoCertificate));
        // With a regenerate alternative that parks nothing, it fits.
        let regenerate = RecoveryPath { steps: vec![step(&p, "cpu", StepKind::Compute, 4.0)], backing: vec![] };
        assert!(book.admit(loan(2, 10.0, vec![parked(700 << 20), regenerate])).is_ok());
        // Backing on a resource with no declared capacity is refused.
        let gpu = p.id("gpu:580").unwrap();
        let bad = RecoveryPath { steps: vec![], backing: vec![Backing { resource: gpu, bytes: 1 }] };
        assert_eq!(book.admit(loan(3, 10.0, vec![bad])), Err(Refusal::NoCertificate));
    }

    #[test]
    fn simultaneous_tier_can_hold_where_any_order_does_not() {
        // Short-deadline 1 ms job and a long 4 ms job on one resource: fine
        // if released together (short first), but if the long one starts
        // first the short one waits 4 ms and misses a 3 ms deadline.
        let p = platform(0.0);
        let loans = vec![loan(1, 3.0, vec![on_4080(&p, 1.0)]), loan(2, 10.0, vec![on_4080(&p, 4.0)])];
        let cert = plan(&p, &loans, Tier::SimultaneousRecall).unwrap();
        assert_eq!(verify(&p, &loans, &cert), Ok(Tier::SimultaneousRecall));
        assert!(plan(&p, &loans, Tier::AnyRecallOrder).is_none());
        // Moving the long recovery to another device removes the blocking.
        let cpu = RecoveryPath { steps: vec![step(&p, "cpu", StepKind::Compute, 6.0)], backing: vec![] };
        let loans = vec![loan(1, 3.0, vec![on_4080(&p, 1.0)]), loan(2, 10.0, vec![on_4080(&p, 4.0), cpu])];
        let cert = plan(&p, &loans, Tier::AnyRecallOrder).unwrap();
        assert_eq!(verify(&p, &loans, &cert), Ok(Tier::AnyRecallOrder));
        assert_eq!(cert.entries.iter().find(|e| e.loan == 2).unwrap().path, 1);
    }

    #[test]
    fn settle_keeps_the_book_certified_and_frees_room() {
        let p = platform(1.0);
        let mut book = LoanBook::new(p.clone(), Tier::AnyRecallOrder);
        book.admit(loan(1, 6.0, vec![on_4080(&p, 2.0)])).unwrap();
        book.admit(loan(2, 6.0, vec![on_4080(&p, 3.0)])).unwrap();
        assert!(book.admit(loan(3, 6.0, vec![on_4080(&p, 2.0)])).is_err());
        assert!(book.settle(1));
        assert!(book.check().is_ok());
        assert_eq!(book.admit(loan(3, 6.0, vec![on_4080(&p, 2.0)])), Ok(Tier::AnyRecallOrder));
    }

    #[test]
    fn invalid_and_duplicate_loans_are_refused() {
        let p = platform(0.0);
        let mut book = LoanBook::new(p.clone(), Tier::SimultaneousRecall);
        assert_eq!(book.admit(loan(1, 6.0, vec![])), Err(Refusal::InvalidLoan));
        assert_eq!(book.admit(loan(1, f64::NAN, vec![on_4080(&p, 1.0)])), Err(Refusal::InvalidLoan));
        book.admit(loan(1, 6.0, vec![on_4080(&p, 1.0)])).unwrap();
        assert_eq!(book.admit(loan(1, 6.0, vec![on_4080(&p, 1.0)])), Err(Refusal::DuplicateId));
        let bad_resource = RecoveryPath {
            steps: vec![Step { resource: 99, kind: StepKind::Compute, bound_ms: 1.0 }],
            backing: vec![],
        };
        assert_eq!(book.admit(loan(2, 6.0, vec![bad_resource])), Err(Refusal::NoCertificate));
    }

    #[test]
    fn certificate_round_trips_as_json() {
        let p = platform(0.0);
        let loans = vec![loan(1, 6.0, vec![on_4080(&p, 2.0)])];
        let cert = plan(&p, &loans, Tier::SimultaneousRecall).unwrap();
        let text = serde_json::to_string(&(&p, &loans, &cert)).unwrap();
        let (p2, loans2, cert2): (Platform, Vec<Loan>, Certificate) = serde_json::from_str(&text).unwrap();
        assert_eq!(verify(&p2, &loans2, &cert2), verify(&p, &loans, &cert));
    }
}
