# VICE UniMemory Trinity: research and development report

Date: 2026-12-01. Protocol version 0.1. Status: research prototype, nothing measured under load yet.

## 1. Verdict

- **The broad architecture is not new.** Lending with possible loss, cross-process VRAM budgets, app-declared deadlines, credit ledgers and recompute-versus-store decisions all exist, several of them shipping in Windows.
- **The closest prior art is recent and specific.** A defensive publication from 29 October 2026 (Technical Disclosure Commons no. 12551) describes a coordinator that arbitrates GPU memory across apps using per-allocation recovery-cost metadata and schedules restoration ahead of next use.
- **One narrow mechanism appears open:** treating the *sum of outstanding recovery work* as a schedulable load with a hard ceiling, so a loan is refused when a simultaneous recall could not finish inside the lenders' deadline slack. This report calls it **recall-schedulable lending**. Section 4 states it as a hypothesis that can fail.
- **Genesis has little to add at runtime on this machine.** One socket, one cache domain, one NUMA node and no firmware memory-tiering tables. Its value is identity and constraints, not speed.
- **Expected benefit is confined to contention.** A single well-behaved foreground app should see zero or slightly negative change.

The absence of prior art is weak evidence: it comes from roughly 80 searches, not an exhaustive review. Nothing here is legal advice or a freedom-to-operate opinion.

## 2. Prior-art comparison

"Verified" means the researcher opened the source page. "Unverified" means details came from search snippets or memory.

| Claim in the directive | Status | Closest existing work | What it lacks |
|---|---|---|---|
| Lend a resource, lose content, rebuild on recall | Shipping | DXGI `OfferResources`/`ReclaimResources`; `OfferVirtualMemory`; Apple purgeable memory; Microsoft patent US8627036B2 (verified) | No borrower, no price, no restore-time estimate |
| Cross-process VRAM arbitration | Shipping | WDDM per-process budgets and notifications (verified) | Unilateral; rebuild cost unmeasured |
| Recovery-cost metadata driving cross-app VRAM eviction | Published | TDCommons 12551, Oct 2026 (verified, not peer reviewed) | No payer, no ledger over time, GPU memory only |
| Revocable grants with a broker | Patented and published | IBM US8966213B2, EMC US8190843B1 (verified); Midas, NSDI 2024 (verified) | Memory only; no deadline analysis |
| Retain vs regenerate vs transfer | Well covered per domain | InferCept (arXiv 2402.01869, verified); HELIX (unverified); Amazon US11010188B1 (verified); every texture streamer | Inside one application, not across apps and devices |
| Credit and debt accounting | Well covered | Karma, OSDI 2023 (verified); HP "CPU debt" US8209682B2 (verified) | Debt is past usage, not future recovery work |
| Borrow now, forced recovery later | Partial | Computational Sprinting Game, ASPLOS 2016 (unverified) | Thermal headroom only |
| Deferred work tracked as debt | Partial | Kachmar and Kaeli 2020 (verified); SILK, ATC 2019 (verified) | Storage background work only |
| App-declared deadlines with admission | Well covered | Rialto, SOSP 1997 (unverified); Android ADPF hint sessions (verified) | Not tied to lending |
| Firmware facts feeding OS policy | Well covered | Intel Thread Director patents (verified); TPP memory tiering (verified) | Not relevant to a single-node desktop |
| GPU preemption and re-execution | Well covered | REEF, OSDI 2022 (verified); MSched 2025 (verified) | Single GPU, ML kernels |
| **A ceiling on outstanding recovery obligations, checked against deadline slack** | **Not found** | TDCommons 12551 is nearest | See section 4 |
| **One accounting across time, memory, bus and compute on a mixed-vendor desktop** | **Not found** | Cinder, EuroSys 2011 (energy only, unverified) | |

A reviewer would likely combine the Microsoft offer/reclaim patent, a broker patent, the Amazon recompute patent and the HP debt patent against any broad claim.

### What existing systems fail to coordinate

Windows knows *who is over budget*. Each application knows *what its data costs to rebuild*. Neither tells the other. So Windows evicts by priority, and the price shows up later as a hitch nobody attributed to the decision that caused it. The unexploited fact is that recovery work is itself a load on a specific device at a specific future moment, and it can be bounded in advance.

## 3. Critique of the brainstorm

- **The simulation's result is its assumptions.** It assumed Foundation cuts CPU waiting by 30% and GPU waiting by 40%, then reported a 16% tail improvement. That is arithmetic, not evidence. The numbers must not be quoted as expected gains.
- **The 20-40% tail-latency targets have no basis yet.** Treat them as wishes until a contention baseline on this PC shows how much avoidable waiting exists.
- **"Lending spare frame time" is the weakest part.** Slack inside a 16.67 ms frame is not transferable to another process without preemption guarantees Windows does not offer user mode. REEF needed GPU kernel changes to do it.
- **Preboot integration is not worth pursuing.** UEFI boot services end before Windows runs, so a preboot component cannot influence runtime. Everything it could learn is already readable from Windows without elevation, which the prototype demonstrates.
- **A third party cannot take VRAM from an unmodified app.** User mode cannot evict, reprioritise or inspect another process's GPU allocations. Lending only works between applications that integrate. For everything else the coordinator can only observe.

## 4. Invention hypothesis

**Recall-schedulable lending.** A coordinator approves a loan only when both hold:

1. The risk-adjusted net benefit is positive (section 6).
2. If every lender recalled at once, all recoveries queued on each recovery device would still finish inside each lender's deadline slack.

Condition 2 is what separates it from cost-ranked arbitration, including TDCommons 12551: a loan that is individually cheap can still be refused because of what is already owed.

**Falsifiable form, on the target PC.** Lender: a 60 fps deadline workload holding retained GPU data (Victory with writeback reuse). Borrower: a second GPU workload. Combined VRAM demand exceeds the RTX 4080 SUPER budget.

| Compared against | Prediction | Falsified if |
|---|---|---|
| Windows default budgeting | Lender p99 frame time no more than 5% worse, and borrower throughput at least 15% higher | Either fails |
| The same coordinator without condition 2 | At least half as many lender deadline misses during recall bursts | Miss rates are within noise |
| Idle coordinator, single app | Overhead under 0.5% of one core, p99 unchanged within noise | Measurable regression |

Method: three separate process runs, 10 warm-up and 30 measured samples per case, randomised case order, raw samples kept, median and p95 and maximum reported. If Windows default is already within 5% on both measures under contention, the mechanism has no value on this machine and the result should be recorded as negative.

## 5. Architecture

| Layer | Reads | Decides | Timescale | Implemented |
|---|---|---|---|---|
| Genesis | ACPI and SMBIOS tables, cache topology, adapters | Nothing. Publishes a manifest and an identity for cache invalidation | Once per boot | Yes |
| Foundation | Per-process GPU memory and engine counters, budget and memory-pressure notifications | Admission of loans; maintains the ledger | 10 ms to seconds | Ledger and decision model only |
| Intelligence | Per-app declarations: deadline, slack, recovery options | Offers and recalls its own resources | Per task or frame | Not yet |

Rules that hold across layers:

- **One vocabulary.** All layers use the types in `trinity-protocol`; a reader refuses a different major version.
- **Provenance on every number.** Measured, declared or modelled. Unmeasured recovery times are widened before use.
- **Three modes, matching UniMemory 0.1.** Off, Shadow (decide and log, never act) and On.
- **Baseline is always safe.** A refusal or a missing coordinator means the app does what it does today.
- **UniMemory 0.1 stays as it is.** Its `um_evaluate` remains the per-resource full-versus-selective decision; Trinity sits above it and never edits it.

## 6. Mathematical model

All times are milliseconds per lender period (for 60 fps, 16.67 ms).

| Symbol | Meaning |
|---|---|
| B | Borrower's critical-path time saved per period |
| p | Probability the lender recalls within a period |
| R | Time to restore the lender's state |
| S | Lender's slack before its own deadline |
| I | Slowdown imposed on third parties |
| C | Coordination overhead |
| k | Risk margin in standard deviations (default 2) |

**Value test.**

    net = B - p * E[max(0, R - S)] - I - C
    approve only if mean(net) - k * std(net) > 0

For normal R with mean m and deviation s, and z = (m - S) / s:

    E[max(0, R - S)] = s * pdf(z) + (m - S) * cdf(z)

**Recall schedulability test.** Let the bound on each recovery be `Rb = m + k * s`. Sort outstanding loans on one recovery device by slack. For every loan j in that order:

    Rb(1) + Rb(2) + ... + Rb(j) <= S(j)

The sum of all `Rb` on a device is its **computational debt**.

**Recovery choice.** Pick the option minimising `m + k * s` among retain (copy back), regenerate (recompute) and transfer (fetch again). Your Phase 9B.2A report gives a real example from this PC: regeneration about 12.1 ms against upload about 3.2 ms per item, so retaining input won there. I took those figures from `research/unimemory/9B2A/report.txt` and did not re-run them.

**Assumptions, each of which can be wrong.**

- Estimates are independent. Recalls are likely correlated (a scene change hits every cache at once), which is why the schedulability test assumes all recalls coincide.
- Recovery times are roughly normal. Latency tails are usually heavier. Once measured, replace `m + k * s` with the observed p95 or p99, as UniMemory 0.1 already does.
- Recoveries on a device run one after another and are not delayed by other work. On a GPU shared with the borrower this is false unless the borrower yields.
- Slack is known. Declared slack is a claim; Foundation must check it against observed frame times.
- With k = 2 and n loans, the chance that some bound is exceeded is at most about n times 2.3%.

## 7. Where this would reduce performance

- **Single foreground application.** Nothing to lend; only overhead. The brainstorm's own simulation showed -0.3%.
- **Mispredicted recall.** Evict then immediately restore is thrashing. Published GPU demand-paging results show order-of-magnitude slowdowns.
- **Fighting Windows.** WDDM already trims budgets. Two controllers on one resource can oscillate.
- **Cross-GPU lending.** The three adapters have separate memory pools. Moving data between them is two PCIe copies through system RAM, not a remap.
- **Integrated GPU.** Its "VRAM" is system RAM, so lending to it takes memory from everything else.
- **Stale decisions.** A user-mode coordinator sees state milliseconds late; published user-level schedulers reject a share of their own decisions for this reason.
- **Priority inversion.** A low-priority borrower holding a resource the foreground needs is the textbook case.
- **Bookkeeping cost.** Transactional resource tracking has cost 10-70% in published OS work when applied broadly. Keep contracts coarse (whole buffers, not pages).

## 8. Feasibility

| Item | Assessment |
|---|---|
| Read-only firmware discovery | Done, user mode, no elevation |
| Observing other processes' GPU use | Feasible through performance counters; needs building |
| Lending between two integrated apps | Feasible; each app offers and reclaims its own resources |
| Lending from unmodified apps | Not feasible without kernel components, which are excluded |
| Per-device PCIe link speed and traffic | Not available to user mode |
| Idle RX 580 as a recovery device | Plausible, unmeasured; depends on its slot's link width |
| Preboot or firmware component | Possible in a VM, no expected runtime value |
| Topology-aware CPU steering | Little to gain: one cache domain, no efficiency cores |

## 9. Roadmap

| Phase | Work | Gate to pass |
|---|---|---|
| 0 | Protocol, decision model, Genesis manifest | Done: 18 tests pass, manifest matches Windows inventory |
| 1 | Foundation observer, read-only: per-process GPU memory, budgets, pressure events, logged | Under 0.5% of one core, measured |
| 2 | Measure recovery costs in Victory through the existing UniMemory shadow diagnostics | Each option has 30+ samples with provenance "measured" |
| 3 | Shadow-mode lending against real traces | Predicted bounds cover at least 97% of observed recoveries |
| 4 | Two-app trial in On mode | Section 4 hypothesis test |
| 5 | Optional C bridge to `UniMemory.dll`; optional Nori integration | Rollback by switching mode to Off |

Excluded throughout: flashing firmware, disabling Secure Boot, microcode changes, driver replacement, kernel components.

## 10. Directions to take it further

These are untested ideas, ordered by how much I think they add.

1. **Separate the recovery device from the lent device.** If evicted data from the RTX 4080 is rebuilt or parked on the idle RX 580, the debt sits on a device the foreground is not using. The model already keeps one ledger per device.
2. **Verified slack.** Shrink an app's credit when its declared slack or recovery time proves optimistic, so trust is earned from measurements.
3. **Interest on debt.** Make a loan more expensive the longer it is outstanding, which bounds how long a lender can be kept waiting.
4. **Energy as a cost dimension.** Add joules beside milliseconds so the choice between regenerate and transfer can favour the lower-power device.
5. **Recovery in predicted slack.** Restore before the predicted recall. Note that TDCommons 12551 already describes this.

## 11. Prototype

| Piece | What it does | Verified by |
|---|---|---|
| `trinity-protocol` | Versioned types, modes, provenance, lending decision, debt ledger | 13 unit tests |
| `trinity-genesis` | Reads ACPI, SMBIOS, cache topology, memory, DXGI adapters; writes a JSON manifest | 5 parser tests and one run on this PC |

Manifest from this PC (`out/genesis-manifest.json`): UEFI with Secure Boot on, Gigabyte B650 AORUS ELITE AX V2 on BIOS F41a, 32 ACPI tables, one PCIe configuration segment covering buses 0-255, 8 cores and 16 threads sharing one 96 MiB L3, two 16 GiB modules at 6000 MT/s, and the RTX 4080 SUPER, RX 580 and integrated Radeon with their budgets. The CPU, cache, memory, board and BIOS values agree with Windows' own inventory.

Not verified or not done:

- No performance measurement of any kind. The lending model has only been exercised with synthetic numbers in tests.
- Firmware lists the x16 slot and an M.2 slot as occupied and a x4 slot as empty, which does not account for the RX 580. Slot data from firmware is often wrong; the RX 580's actual link width is unknown.
- The RTX 4080 SUPER appears twice with different adapter IDs, as it does in UniMemory 0.1. Cause not investigated.
- Windows exposes only the first ACPI table per signature, so later SSDTs are not individually read.
- No Foundation observer and no application integration exist yet.
