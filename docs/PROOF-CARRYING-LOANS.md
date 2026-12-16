# Proof-carrying resource loans

Part 2 of the Trinity report. Date: 2026-12-01. Private research; not for publication.

## 1. Verdict

- **The mechanism works as a model and is implemented.** Every admitted loan set carries a recovery schedule that a separate checker validates. Alternative recovery paths on the CPU or RX 580 are chosen inside that schedule.
- **One tier is proven, one is not.** The strong tier never missed a deadline in about 585,000 simulated recall patterns. The weak tier missed in roughly 0.7% to 5.7% of patterns, depending on conditions.
- **On Windows every guarantee is conditional on step-time bounds that cannot be proven.** In your own recorded Victory samples, a bound set to the largest time seen in two runs was exceeded by 3.8% of samples in the third run.
- **Novelty is narrower than the name suggests.** Each ingredient is textbook. A reviewer would call the strong tier a direct application of a 1991 scheduling test. What remains distinctive is modest (section 3).
- **No performance gain has been shown.** Nothing here ran a lending workload. The only hardware numbers are the observer's overhead and the replay of recorded timings.

## 2. Comparison with the four named works

"Opened" means the researcher loaded the page. Paper bodies were mostly not readable, so details rest on abstracts.

| Work | What it does | What it lacks relative to this mechanism |
|---|---|---|
| BRUMM (Reusch, Roitzsch, Schirmeier, ECRTS 2026; landing page opened) | Predicts and accounts the time to reclaim an application's memory; enforces a latency budget through a quota in the L4Re microkernel | One scalar budget, one resource, no restoring of the lender's data, no deadlines per lender, no alternative paths, no certificate; runs on a microkernel with analysable code paths |
| RTGPU (Zou, Li, Gill, Zhang, IEEE TPDS 2023; arXiv abstract opened) | Hard-deadline analysis of tasks made of CPU segments, memory-copy segments and GPU kernels | Periodic application tasks on one GPU; no lending, no recall-triggered recovery, no choice between devices |
| MSched (Shen and others, arXiv 2512.24637; abstract opened) | Predicts GPU working sets and migrates them in a batch at context switch | A throughput system: no deadlines, no admission test, no guarantee |
| TDCommons 12551 (Yadav, 29 Oct 2026; abstract page opened, PDF blocked) | Coordinator arbitrates GPU memory across apps from recovery-cost metadata and schedules restoration | From the abstract: no feasibility test over outstanding restorations, no restoration deadlines, no cap on total restoration work, no simultaneous-recall analysis, no second device, no certificate. The full text could contradict any of these and should be read before relying on this row |

Other close work:

- **CertiCAN (RTAS 2019).** A small certified checker validates the output of an untrusted schedulability analyser. That is the same "heuristic finder, simple verifier" split used here.
- **Hard real-time garbage collection (Kalibera and others, RTSS 2009; Henriksson 1998).** Reclamation work included in a schedulability test.
- **Fault-tolerant real-time analysis (Burns, Davis, Punnekkat, 1996 onward).** Recovery folded into deadline analysis under an assumption about how often faults arrive, which mirrors the two tiers here.
- **GPUSync (Elliott, Ward, Anderson, RTSS 2013/2014).** Multi-GPU real-time locking, including non-preemptive copy engines.
- **Non-preemptive EDF (Jeffay, Stanat, Martel 1991; George, Rivierre, Spuri 1996).** The source of the strong tier's test.

## 3. What is and is not distinctive

| Element | Coverage in prior work | Closest |
|---|---|---|
| A checkable recovery certificate attached to a grant | Partial: the checker pattern exists, not attached to grants | CertiCAN |
| Admission by joint schedulability of all outstanding recoveries | Partial: a scalar budget exists, not a schedule | BRUMM |
| Multi-resource recovery chains with a choice of device | Partial: multi-GPU task migration exists, not recovery path choice | GPUSync |
| Two guarantee tiers | Not found as such | Burns and Punnekkat (analogous) |

**Expected objection:** "apply standard real-time admission control and a result checker to the TDCommons 12551 setting." That objection is fair for the strong tier.

**What I could not find in one place:**

- A concrete witness schedule over the whole loan set, re-validated at every admission, instead of a scalar budget.
- Recovery paths across devices selected inside that witness.
- An explicit split between a proven any-order tier and a witness-only tier.

This rests on about a dozen further searches. It is not a clearance and not legal advice.

## 4. The mechanism

A **platform** lists resources: `cpu`, `gpu:4080`, `link:4080`, `gpu:580`, `link:580`, and memory pools with a capacity.

A **loan** has an id, a content version, a deadline (time allowed from recall to restored) and one or more **recovery paths**. A path is a chain of non-preemptible steps, each on one resource with a duration bound, plus any backing memory it keeps parked.

A **certificate** names one path per loan and a start time for every step.

**The checker** accepts a certificate only if:

1. It covers exactly the outstanding loans, at their current content versions.
2. Within each loan, steps run in order.
3. No two steps overlap on a resource.
4. Every loan finishes before its deadline minus the safety allowance.
5. Parked backing memory fits each pool's capacity.

**Admission** searches for a certificate for the existing loans plus the new one, and may move existing loans to other paths. If the search finds none, the loan is refused. The search is a bounded heuristic, so it can refuse a set that is feasible. Because the checker is separate, a faulty search cannot admit an infeasible set.

### Two tiers

| Tier | Claim | Dispatch rule it requires | Status |
|---|---|---|---|
| Simultaneous recall | If all lenders recall together, every recovery meets its deadline | Replay the certified start times exactly | Holds by construction |
| Any recall order | For any recall times, every recovery meets its deadline | Each recovery holds its whole resource group; within a group, earliest deadline first, never idle | Proven under the assumptions below |

The any-order test: merge resources that share any loan into groups. For each loan j in a group, with total recovery time C and deadline D:

    sum of C(i) for D(i) <= D(j)  +  largest C(i) with D(i) > D(j)  <=  D(j)

The second term is blocking: a longer recovery that started just before a more urgent recall arrived.

**Assumptions the proof depends on:**

- Every step finishes within its bound.
- Nothing outside the coordinator occupies a recovery resource during recovery.
- A loan is not re-admitted until its previous recovery deadline has passed.
- Dispatch follows the rule in the table.

## 5. Attacking the guarantee

This is a simulation of the model, not a hardware measurement. Three seeds, about 2,000 random loan sets per tier per seed, 100 recall patterns each. Full output: `out/falsify-model-simulation.txt`.

| Admitted at | Recall pattern | Dispatch | Patterns with a missed deadline |
|---|---|---|---|
| Any order | Random times, steps 30–100% of bound | Whole group, earliest deadline first | 0 of about 585,000 |
| Any order | Same | Per step, earliest deadline first | 1 of about 585,000 |
| Simultaneous only | All together, steps exactly at bound | Per step, earliest deadline first | 4.7% to 5.7% |
| Simultaneous only | All together, steps 30–100% of bound | Per step, earliest deadline first | 0.7% to 0.8% |
| Simultaneous only | Random times, steps 30–100% of bound | Per step, earliest deadline first | 0.7% to 0.8% |

What this shows:

- **The strong tier held.** No counterexample to the proven case was found.
- **The proof does not transfer to finer dispatch.** Releasing resources between steps produced one miss even on a set admitted at the strong tier.
- **A simultaneous-recall certificate is only valid if replayed.** A dispatcher that re-derives the order online misses deadlines even when all recalls arrive together, because a later-deadline recovery can take a free resource that a more urgent one needs next.
- **A scalar debt ceiling is insufficient, as you said.** The Part 1 ceiling admits a short-deadline loan next to a long recovery on the same device; the blocking term refuses it (test `simultaneous_tier_can_hold_where_any_order_does_not`).

### Where the strong tier costs you

- It serialises everything in a resource group, so it admits fewer loans. In the simulation it admitted about 3.8 loans per set against 4.4 for the weak tier.
- Any recovery path that ends on the RTX 4080 joins the 4080's group. Rebuilding on the RX 580 only relieves the 4080 if the result does not have to be copied onto it under the same deadline (test `shared_link_makes_alternative_paths_collide`).

## 6. Step bounds on Windows: recorded Victory timings

Source: your Victory benchmark samples from 29 November (`AppData\Local\VICE-KNIGHTS\benchmarks\20261129-001312`, base commit 895c127). I did not run these workloads; I replayed the recorded files. For each case, a bound was learned from runs 1 and 2 and tested against run 3. Full output: `out/victory-bound-calibration.txt`.

| Data | Bound rule | Run-3 samples within bound | Worst sample vs bound | Bound vs median |
|---|---|---|---|---|
| density64-v2 total time, 96 cases, 2,880 tested | Largest seen | 96.18% | 1.84x | 1.25x |
| | Largest seen x1.25 | 99.79% | 1.47x | 1.56x |
| | Largest seen x2 | 100% | 0.92x | 2.50x |
| density64-v2 GPU readback step | Largest seen | 97.67% | 1.27x | 1.49x |
| | Largest seen x1.25 | 99.97% | 1.01x | 1.86x |
| selective64 total time, 12 cases, 360 tested | Largest seen | 97.22% | 1.44x | 1.60x |
| | Largest seen x2 | 100% | 0.72x | 3.20x |

With 60 training samples per case, the 99th percentile equals the largest value, so those rows are identical.

What this shows:

- **The largest time ever observed is not a bound.** It failed for 2% to 4% of later samples.
- **Safety is expensive.** Covering every held-out sample needed a bound 2.5 to 3.2 times the median, which shrinks how much can be lent.
- **These are quiet-machine benchmark timings.** Under real contention, the situation lending is meant for, tails will be worse. That has not been measured.
- **They are readback, compute and upload timings from benchmarks,** standing in for recovery steps. Recovery inside the live renderer has not been instrumented.

So the claim on Windows is a checked schedule under measured bounds with a known miss rate, never a hard guarantee.

## 7. Foundation observer

`trinity-foundation` samples Windows performance counters: GPU memory per process and adapter, GPU engine use per process, available memory, and Windows' low-memory signal. It changes nothing and needs no elevation.

One 20-second run on this PC at one sample per second: 20 samples, 46.9 ms of CPU, 0.23% of one core. CPU time is reported in 15.6 ms steps, so that figure is coarse. It is under the 0.5% gate.

What it saw at that moment: about 10.4 GiB of the RTX 4080 SUPER's dedicated memory in use, 9.1 GiB of it by OBS; the RX 580 and the integrated GPU holding nothing. That is one snapshot, and the adapter identifiers match the Genesis manifest.

Not built: budget-change notifications, per-process CPU pressure, storage, any control action.

## 8. Compatibility with UniMemory

- **UniMemory 0.1.2 was not found on this PC.** I searched user folders, program folders and app data by file name. Only the 0.1.0 source and the DLL built from it on 30 November exist, in `source\FredoVI-Claude-Evidence\20261130-unimemory`. Compatibility with 0.1.2 is therefore unverified.
- **Against the 0.1.0 DLL** (SHA-256 `137e8b1b…5ebac3`, ABI 1): Trinity's mode parser and mode-file reader agree with the DLL's own `um_mode_from_text` and `um_read_mode` on 24 inputs each, including edge cases.
- **One application, one control panel.** Trinity has no mode of its own. It reads the same mode file the control panel writes, and defaults to Off.

To repeat the check against 0.1.2, set `UNIMEMORY_DLL` to its DLL and run the `um_compat` test.

## 9. Where the hypothesis stands

| Claim | Status |
|---|---|
| A loan set can carry an independently checkable recovery schedule | Demonstrated in code |
| Admission can refuse a loan that breaks an existing obligation | Demonstrated in code |
| Alternative paths on the CPU or RX 580 can admit loans a single device cannot | Demonstrated in the model; unmeasured on hardware |
| Any-order guarantee holds under its assumptions | Proven by a standard argument; no counterexample in simulation |
| Simultaneous-recall certificates survive staggered recalls | False |
| Step bounds can be learned from measurement on Windows | Only statistically; 2–4% exceedance at the observed maximum |
| The mechanism improves latency or throughput | Untested |
| The mechanism is novel | Unverified; narrower than first hoped |

## 10. Live renderer timings and shadow-mode lending (2026-12-02)

Section 6 used benchmark files. This section uses timings recorded inside the running game.

**Recording.** Opt-in timers were added to the renderer the game runs on (`ATG12`, `crates/victory-gpu/src/recovery_timing.rs`): `refresh` (title memory copied into the host copy), `copy_back` (what shaders wrote put back into title memory, `land_back` and `land_card`) and `submit_to_proven` (from sending a submission to its fence being seen complete). Three runs of 90 s in the world at 4K, the game alone on the PC, OBS off: 5.2 million rows in `..ecovery-timings	imings.csv`.

| Step | Rows per run | Median | Largest | Bytes per run |
|---|---|---|---|---|
| refresh | 1.0 to 1.5 million | 3 to 7 us | 210 ms | 134 to 151 GB |
| copy_back | 0.24 to 0.46 million | 4 us | 3.1 ms | 1.2 to 1.8 GB |
| submit_to_proven | 27,000 to 48,000 | 11 to 15 ms | 212 ms | not recorded |

**Shadow mode.** `trinity-foundation shadow` learns one bound per step and size class from runs 1 and 2, forms one loan per refresh size class (recovery = that refresh on the CPU, then one submit-to-proven wait on the card), offers the loans to a `LoanBook` at the any-recall-order tier for a list of deadlines, and replays each admitted set's certificate with run 3's step times, all loans recalled together. It decides and logs; nothing is lent. Full output: `out/shadow-victory-20261202.txt`.

| Bound rule | Held-out step times inside bound | Shortest deadline with a loan admitted | Late recoveries in replay |
|---|---|---|---|
| Largest seen x2 | 100.000% (1 of 2.0 million over) | 500 ms | 0 |
| 99.9th percentile x1.25 | 99.965% | 100 ms | 0 |
| 99th percentile | 99.265% | 50 ms | 21 of 20,000 at 50 ms, 22 of 40,000 at 100 ms |

What this shows:

- **The phase 3 gate (97% of held-out step times inside their bound) is met under all three rules,** on one held-out run.
- **No loan is admitted at a frame deadline (16.7 or 33.3 ms) under any rule.** The wait for the card alone has a median of 13.6 ms and a bound of 48 to 424 ms. On this renderer, recall-schedulable lending is confined to deadlines of 50 ms and longer, which means content a frame can go without, never content the next frame needs.
- **Safety versus lending is the trade of section 6 again, steeper.** The safe bound is 45 times the median here against 2.5 to 3.2 times in the benchmarks: the live renderer's tails are far longer.
- **A bound that covers 99.3% of step times still produced late recoveries** (about 0.1% of recalls at 50 ms). A covered share of step times is not a covered share of recoveries.

Limits:

- The recoveries are pairings of step times taken from different moments of the held-out run. The renderer lent nothing while it was timed.
- The three runs were not alike: the game's window was in front 94%, 63% and 0% of the time. The held-out run was the easy one (25 fps against 19 to 20), which flatters every row above.
- An earlier pair of runs the same evening held one submission that took 1.39 s to be proven, 14 times the largest seen in the run before it. It did not recur in these three runs and its cause is unknown. With it, "largest seen x2" fails.
- `submit_to_proven` has no size and is one group; `refresh` is grouped only by a 16x size class. Finer groups would tighten the bounds.
- One application, no contention. The case lending is for is still unmeasured.
- The timings also show the game itself copies about 140 GB a run in `refresh`, 21 to 25 ms of each frame. That is a renderer cost and nothing lending addresses.

## 11. Next steps

1. Find or supply UniMemory 0.1.2 and rerun the compatibility check.
2. Read the full TDCommons 12551 PDF by hand.
3. Instrument recovery in the Victory renderer: time re-upload, CPU regeneration and RX 580 regeneration for one retained buffer type, 30 or more samples each, with OBS off and then on. *Partly done 2026-12-02 (section 10): refresh, copy-back and submit-to-proven are timed in the live renderer with OBS off. Regeneration on the CPU or the RX 580 and a run with OBS on are still open.*
4. Measure RX 580 to RTX 4080 copy time, which decides whether the second-GPU path is ever worth choosing.
5. Add budget-change notifications to the observer.
6. Only then run the two-application test from Part 1, section 4.
