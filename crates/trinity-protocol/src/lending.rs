//! Recovery-backed lending: the decision model.
//!
//! A loan moves a resource from a lender to a borrower. The lender keeps a
//! *recovery obligation*: the work needed to get its state back if it
//! recalls the resource. Two tests gate every loan:
//!
//! 1. **Value test.** Expected net benefit must stay positive after
//!    subtracting `risk_k` standard deviations:
//!    `net = B - p * E[max(0, R - S)] - I - C`.
//! 2. **Recall schedulability test.** If every lender recalled at the same
//!    instant, all recoveries queued on one recovery device must still
//!    finish inside each lender's slack (earliest-slack-first order).
//!
//! All times are milliseconds per lender period. Estimates are treated as
//! independent and roughly normal; both are assumptions, not facts.

use serde::{Deserialize, Serialize};

use crate::{Estimate, Mode, Provenance, ResourceKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryMethod {
    /// Keep a copy somewhere cheaper; recovery is a copy back.
    Retain,
    /// Recompute from inputs the lender still holds.
    Regenerate,
    /// Fetch again from storage or another device.
    Transfer,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RecoveryOption {
    pub method: RecoveryMethod,
    /// Device whose time the recovery consumes.
    pub device: ResourceKind,
    pub time_ms: Estimate,
    /// Bytes that cross a bus during recovery.
    pub bytes_moved: u64,
    /// Bytes held elsewhere for the whole life of the loan.
    pub bytes_parked: u64,
    pub provenance: Provenance,
}

/// Pick the option with the lowest risk-adjusted time. Ties keep the first.
pub fn choose_recovery(options: &[RecoveryOption], risk_k: f64) -> Option<RecoveryOption> {
    options.iter().copied().min_by(|a, b| {
        let ka = a.time_ms.mean + risk_k * a.time_ms.std;
        let kb = b.time_ms.mean + risk_k * b.time_ms.std;
        ka.total_cmp(&kb)
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoanRequest {
    pub id: u64,
    pub resource: ResourceKind,
    pub amount: u64,
    /// Borrower's critical-path time saved per lender period.
    pub benefit_ms: Estimate,
    /// Probability the lender needs the resource back within one period.
    pub recall_probability: f64,
    pub recovery: RecoveryOption,
    /// Lender's spare time before its own deadline in a period.
    pub lender_slack_ms: f64,
    /// Slowdown imposed on third parties (cache, bus, scheduler).
    pub interference_ms: Estimate,
    /// Cost of asking: sampling, bookkeeping, the decision itself.
    pub overhead_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    pub mode: Mode,
    /// Standard deviations of safety margin. 0 = risk neutral.
    pub risk_k: f64,
    /// Declared and modelled numbers are widened by this factor until a
    /// measurement replaces them.
    pub unmeasured_std_inflation: f64,
}

impl Default for Policy {
    fn default() -> Self {
        Self { mode: Mode::Off, risk_k: 2.0, unmeasured_std_inflation: 2.0 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Approve,
    RefuseOff,
    RefuseInvalid,
    RefuseNoNetBenefit,
    RefuseRecallUnschedulable,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    /// What the model concluded.
    pub verdict: Verdict,
    /// Whether the caller may act on it. False in `Off` and `Shadow`.
    pub effective: bool,
    pub net_ms: Estimate,
    /// Expected deadline overrun charged to the lender per period.
    pub expected_overrun_ms: f64,
    /// Upper-bound recovery time this loan adds to the ledger.
    pub recovery_bound_ms: f64,
}

/// Outstanding loans. The sum of their recovery bounds is the system's
/// computational debt.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Ledger {
    loans: Vec<Outstanding>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Outstanding {
    pub id: u64,
    pub device: ResourceKind,
    pub recovery_bound_ms: f64,
    pub lender_slack_ms: f64,
}

impl Ledger {
    pub fn loans(&self) -> &[Outstanding] {
        &self.loans
    }

    pub fn debt_ms(&self, device: ResourceKind) -> f64 {
        self.loans.iter().filter(|l| l.device == device).map(|l| l.recovery_bound_ms).sum()
    }

    /// Returning a loan retires its obligation.
    pub fn settle(&mut self, id: u64) -> bool {
        let before = self.loans.len();
        self.loans.retain(|l| l.id != id);
        self.loans.len() != before
    }

    /// Simultaneous-recall feasibility on one device: serve recoveries in
    /// order of slack; each must finish before its own slack runs out.
    pub fn recall_schedulable_with(&self, candidate: Outstanding) -> bool {
        let mut set: Vec<Outstanding> =
            self.loans.iter().copied().filter(|l| l.device == candidate.device).collect();
        set.push(candidate);
        set.sort_by(|a, b| a.lender_slack_ms.total_cmp(&b.lender_slack_ms));
        let mut elapsed = 0.0;
        set.iter().all(|l| {
            elapsed += l.recovery_bound_ms;
            elapsed <= l.lender_slack_ms
        })
    }

    /// Evaluate a request and, if approved and effective, record it.
    pub fn request(&mut self, req: &LoanRequest, policy: &Policy) -> Decision {
        let d = evaluate(req, self, policy);
        if d.verdict == Verdict::Approve && d.effective {
            self.loans.push(Outstanding {
                id: req.id,
                device: req.recovery.device,
                recovery_bound_ms: d.recovery_bound_ms,
                lender_slack_ms: req.lender_slack_ms,
            });
        }
        d
    }
}

pub fn evaluate(req: &LoanRequest, ledger: &Ledger, policy: &Policy) -> Decision {
    let refuse = |verdict| Decision {
        verdict,
        effective: false,
        net_ms: Estimate::ZERO,
        expected_overrun_ms: 0.0,
        recovery_bound_ms: 0.0,
    };
    if policy.mode == Mode::Off {
        return refuse(Verdict::RefuseOff);
    }
    let finite = [
        req.benefit_ms.mean,
        req.benefit_ms.std,
        req.recovery.time_ms.mean,
        req.recovery.time_ms.std,
        req.interference_ms.mean,
        req.interference_ms.std,
        req.lender_slack_ms,
        req.overhead_ms,
        req.recall_probability,
    ]
    .iter()
    .all(|v| v.is_finite());
    if !finite
        || !(0.0..=1.0).contains(&req.recall_probability)
        || req.recovery.time_ms.mean < 0.0
        || req.lender_slack_ms < 0.0
        || req.overhead_ms < 0.0
        || ledger.loans.iter().any(|l| l.id == req.id)
    {
        return refuse(Verdict::RefuseInvalid);
    }

    let mut recovery = req.recovery.time_ms;
    if req.recovery.provenance != Provenance::Measured {
        recovery.std *= policy.unmeasured_std_inflation;
    }
    let overrun = expected_excess(recovery, req.lender_slack_ms);
    let p = req.recall_probability;
    // Variance of the recall cost: Bernoulli(p) times an overrun whose own
    // spread is bounded above by the recovery spread.
    let recall_cost = Estimate::new(
        p * overrun,
        (p * recovery.std * recovery.std + p * (1.0 - p) * overrun * overrun).sqrt(),
    );
    let net = req
        .benefit_ms
        .combine(recall_cost, -1.0)
        .combine(req.interference_ms, -1.0)
        .combine(Estimate::exact(req.overhead_ms), -1.0);
    let recovery_bound_ms = recovery.mean + policy.risk_k * recovery.std;

    let verdict = if net.mean - policy.risk_k * net.std <= 0.0 {
        Verdict::RefuseNoNetBenefit
    } else if !ledger.recall_schedulable_with(Outstanding {
        id: req.id,
        device: req.recovery.device,
        recovery_bound_ms,
        lender_slack_ms: req.lender_slack_ms,
    }) {
        Verdict::RefuseRecallUnschedulable
    } else {
        Verdict::Approve
    };
    Decision {
        verdict,
        effective: verdict == Verdict::Approve && policy.mode == Mode::On,
        net_ms: net,
        expected_overrun_ms: overrun,
        recovery_bound_ms,
    }
}

/// `E[max(0, X - threshold)]` for normal `X`.
pub fn expected_excess(x: Estimate, threshold: f64) -> f64 {
    let d = x.mean - threshold;
    if x.std <= f64::EPSILON {
        return d.max(0.0);
    }
    let z = d / x.std;
    x.std * normal_pdf(z) + d * normal_cdf(z)
}

fn normal_pdf(z: f64) -> f64 {
    (-0.5 * z * z).exp() / (2.0 * std::f64::consts::PI).sqrt()
}

/// Abramowitz & Stegun 26.2.17, absolute error below 7.5e-8.
fn normal_cdf(z: f64) -> f64 {
    let t = 1.0 / (1.0 + 0.231_641_9 * z.abs());
    let poly = t
        * (0.319_381_530
            + t * (-0.356_563_782 + t * (1.781_477_937 + t * (-1.821_255_978 + t * 1.330_274_429))));
    let upper = normal_pdf(z) * poly;
    if z >= 0.0 {
        1.0 - upper
    } else {
        upper
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option(mean: f64, std: f64) -> RecoveryOption {
        RecoveryOption {
            method: RecoveryMethod::Regenerate,
            device: ResourceKind::GpuTime,
            time_ms: Estimate::new(mean, std),
            bytes_moved: 0,
            bytes_parked: 0,
            provenance: Provenance::Measured,
        }
    }

    fn request(id: u64, recovery_ms: f64, slack_ms: f64) -> LoanRequest {
        LoanRequest {
            id,
            resource: ResourceKind::VideoMemory,
            amount: 64 << 20,
            benefit_ms: Estimate::new(3.0, 0.3),
            recall_probability: 0.05,
            recovery: option(recovery_ms, 0.2),
            lender_slack_ms: slack_ms,
            interference_ms: Estimate::new(0.2, 0.05),
            overhead_ms: 0.05,
        }
    }

    fn on() -> Policy {
        Policy { mode: Mode::On, ..Policy::default() }
    }

    #[test]
    fn off_refuses_everything() {
        let d = evaluate(&request(1, 1.0, 4.0), &Ledger::default(), &Policy::default());
        assert_eq!(d.verdict, Verdict::RefuseOff);
        assert!(!d.effective);
    }

    #[test]
    fn shadow_decides_but_never_acts() {
        let mut ledger = Ledger::default();
        let policy = Policy { mode: Mode::Shadow, ..Policy::default() };
        let d = ledger.request(&request(1, 1.0, 4.0), &policy);
        assert_eq!(d.verdict, Verdict::Approve);
        assert!(!d.effective);
        assert!(ledger.loans().is_empty());
    }

    #[test]
    fn cheap_recovery_inside_slack_is_approved() {
        let d = evaluate(&request(1, 1.0, 4.0), &Ledger::default(), &on());
        assert_eq!(d.verdict, Verdict::Approve);
        assert!(d.expected_overrun_ms < 1e-6);
        assert!(d.net_ms.mean > 2.5);
    }

    #[test]
    fn likely_recall_with_slow_recovery_is_refused() {
        let mut req = request(1, 40.0, 4.0);
        req.recall_probability = 0.5;
        let d = evaluate(&req, &Ledger::default(), &on());
        assert_eq!(d.verdict, Verdict::RefuseNoNetBenefit);
        assert!((d.expected_overrun_ms - 36.0).abs() < 1e-3);
    }

    #[test]
    fn uncertainty_alone_can_refuse() {
        let mut req = request(1, 1.0, 4.0);
        req.benefit_ms = Estimate::new(1.0, 1.0);
        assert_eq!(evaluate(&req, &Ledger::default(), &on()).verdict, Verdict::RefuseNoNetBenefit);
    }

    #[test]
    fn unmeasured_recovery_is_treated_as_wider() {
        let mut declared = request(1, 3.0, 4.0);
        declared.recovery.provenance = Provenance::Declared;
        let measured = evaluate(&request(1, 3.0, 4.0), &Ledger::default(), &on());
        let widened = evaluate(&declared, &Ledger::default(), &on());
        assert!(widened.recovery_bound_ms > measured.recovery_bound_ms);
    }

    #[test]
    fn debt_ceiling_stops_the_loan_that_breaks_recall() {
        let mut ledger = Ledger::default();
        // Each recovery is bounded at 1.4 ms; every lender has 4 ms of slack.
        assert_eq!(ledger.request(&request(1, 1.0, 4.0), &on()).verdict, Verdict::Approve);
        assert_eq!(ledger.request(&request(2, 1.0, 4.0), &on()).verdict, Verdict::Approve);
        // A third would need 4.2 ms of recovery inside 4 ms.
        let third = ledger.request(&request(3, 1.0, 4.0), &on());
        assert_eq!(third.verdict, Verdict::RefuseRecallUnschedulable);
        assert!((ledger.debt_ms(ResourceKind::GpuTime) - 2.8).abs() < 1e-9);
        // Settling one frees room.
        assert!(ledger.settle(1));
        assert_eq!(ledger.request(&request(3, 1.0, 4.0), &on()).verdict, Verdict::Approve);
    }

    #[test]
    fn recoveries_on_different_devices_do_not_compete() {
        let mut ledger = Ledger::default();
        ledger.request(&request(1, 1.0, 4.0), &on());
        ledger.request(&request(2, 1.0, 4.0), &on());
        let mut cpu = request(3, 1.0, 4.0);
        cpu.recovery.device = ResourceKind::CpuTime;
        assert_eq!(ledger.request(&cpu, &on()).verdict, Verdict::Approve);
    }

    #[test]
    fn invalid_inputs_are_refused() {
        let mut req = request(1, 1.0, 4.0);
        req.recall_probability = 1.5;
        assert_eq!(evaluate(&req, &Ledger::default(), &on()).verdict, Verdict::RefuseInvalid);
        let mut req = request(1, 1.0, 4.0);
        req.benefit_ms.mean = f64::NAN;
        assert_eq!(evaluate(&req, &Ledger::default(), &on()).verdict, Verdict::RefuseInvalid);
    }

    #[test]
    fn duplicate_loan_id_is_refused() {
        let mut ledger = Ledger::default();
        ledger.request(&request(1, 1.0, 4.0), &on());
        assert_eq!(ledger.request(&request(1, 1.0, 4.0), &on()).verdict, Verdict::RefuseInvalid);
    }

    #[test]
    fn choose_recovery_prefers_lowest_risk_adjusted_time() {
        // Shaped like Phase 9B.2A: regenerate ~12.1 ms vs re-upload ~3.2 ms.
        let regenerate = option(12.1, 0.3);
        let mut transfer = option(3.2, 0.4);
        transfer.method = RecoveryMethod::Transfer;
        let pick = choose_recovery(&[regenerate, transfer], 2.0).unwrap();
        assert_eq!(pick.method, RecoveryMethod::Transfer);
        // A fast but erratic option loses once risk is priced in.
        let mut erratic = option(3.0, 6.0);
        erratic.method = RecoveryMethod::Retain;
        assert_eq!(choose_recovery(&[erratic, transfer], 2.0).unwrap().method, RecoveryMethod::Transfer);
        assert_eq!(choose_recovery(&[erratic, transfer], 0.0).unwrap().method, RecoveryMethod::Retain);
    }

    #[test]
    fn expected_excess_matches_known_values() {
        assert!((expected_excess(Estimate::new(0.0, 1.0), 0.0) - 0.398_942_3).abs() < 1e-6);
        assert_eq!(expected_excess(Estimate::exact(5.0), 3.0), 2.0);
        assert_eq!(expected_excess(Estimate::exact(1.0), 3.0), 0.0);
    }

    #[test]
    fn contract_round_trips_as_json() {
        let req = request(7, 1.0, 4.0);
        let text = serde_json::to_string(&req).unwrap();
        assert_eq!(serde_json::from_str::<LoanRequest>(&text).unwrap(), req);
    }
}
