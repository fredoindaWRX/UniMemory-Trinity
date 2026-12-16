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
| 2 | Measure recovery costs in Victory through the existing UniMemory shadow diagnostics | Each option has 30+ samples with provenance "measured". Met on 2026-12-02 for refresh, copy-back and submit-to-proven in the live renderer, game alone on the PC (Part 2, section 10) |
| 3 | Shadow-mode lending against real traces | Predicted bounds cover at least 97% of observed recoveries. Met on 2026-12-02 for step times on one held-out run (99.3% to 100%); recoveries are modelled pairings of steps, not recorded ones (Part 2, section 10) |
| 4 | Two-app trial in On mode | Section 4 hypothesis test. First run lent nothing; rerun on the RX 580 on 2026-12-03 exercised lending: fewer late buffers than naive lending but the guarantee was broken in two of three rounds (section 12). Not passed |
| 5 | Optional C bridge to `UniMemory.dll`; optional Nori integration | Rollback by switching mode to Off |

Excluded throughout: flashing firmware, disabling Secure Boot, microcode changes, driver replacement, kernel components. On 2026-12-03 the owner lifted the last one for a virtual machine only: real firmware and kernel parts are built and run in a VM first (section 14). Nothing on the PC itself is changed.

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

## 12. Two-app trial (2026-12-03)

`trinity-trial run`, RTX 4080 SUPER, 256 MB chunks, lender keeps 4 and can lend 16, deadline 250 ms, 3 rounds of 30 s. Evidence in `out/trial-20261203/`.

| Case | Lender frame median | Late burst buffers | Borrower chunks/s | Lent per offer |
|---|---|---|---|---|
| alone | 1.21 ms | 0/480 | none | 0 |
| windows (both take everything, 18.4 GB asked of 15.3 GB) | 7.35 ms | 249/480 | 259.8 | 0 |
| naive | 1.03 ms | 0/480 | 123.5 | 0 |
| trinity | 1.11 ms | 84/480 | 124.7 | 0 |

- The hypothesis is not tested. In every `naive` and `trinity` round the borrower's release bound (about 215 ms) plus one restore (about 100 ms) exceeded the 250 ms deadline, so both rules lent nothing and behaved the same: a fixed split of the card.
- What the trial does show: keeping the borrower inside its share removed every late buffer and brought the lender's frame time back to its alone value, at the cost of half the borrower's throughput.
- The 84 late buffers and 107 late frames under `trinity` all come from round 1, where calibration itself measured a 1690 ms restore and the case took 76 s instead of 42 s. Cause, reported by the game session afterwards: a game bench ran from 23:42:52 to 23:44:46 and held up to about 15.5 GB of the card, overlapping exactly this case (and `idle` round 1, which showed no harm). Round 1 of `trinity` is therefore contaminated and should be discarded; rounds 2 and 3 had no late buffers or frames.
- To test lending, rerun with a deadline that leaves room (`--deadline-ms 1000`) or smaller chunks, on an idle PC.

### Rerun on the RX 580 (2026-12-03)

Owner's suggestion: use the RX 580, which the game does not touch. `--adapter 580 --chunk-mb 32 --deadline-ms 600`, 3 rounds of 30 s, lender can lend 16 buffers. Evidence in `out/trial-rx580-20261203/`. The card restores a 32 MB buffer in about 70 to 90 ms under load, so one restore fits the deadline and sixteen do not: the case that separates the two rules.

| Case | Lent per offer | Late burst buffers | Worst burst | Late frames | Borrower chunks/s |
|---|---|---|---|---|---|
| alone | 0 | 0/480 | 34 ms | 4/5403 | none |
| naive | 16 | 180/480 | 1718 ms | 1059/5400 | 698 |
| trinity | 8 (7 in one round) | 42/480 (0, 18, 24 by round) | 1003 ms | 1402/5414 | 257 |

- Lending was exercised this time. The Trinity rule lent half of what the naive rule lent and had 77% fewer late buffers.
- Its guarantee did not hold. An admitted loan is supposed to come back inside the deadline every time; in two of three rounds it did not (worst 1003 and 1178 ms against 600 ms). The restore bound measured before each case (70 to 83 ms) was too low for what happened during it.
- It cost more than it saved elsewhere: the borrower ran at 37% of its naive speed, and the lender had more late frames, not fewer.
- Not clean: the game was running on the RTX 4080 throughout and a new game process started during the trial, so the processors were shared. That may be why the bound was exceeded; it was not isolated.
- Verdict: the hypothesis is not supported as stated. Fewer misses than naive lending, but not the zero the certificate promises, and at a high price in throughput.

## 13. The suite (2026-12-02)

`crates/trinity-suite` builds one program, `trinity`, with the three layers as threads on one message bus and one shared model (a section per layer, written by that layer only).

| Layer | Attached to | Sends |
|---|---|---|
| Genesis | Firmware: ACPI, SMBIOS, firmware settings, read from user mode | Capabilities and limits to Foundation; the machine's identity and what is known about each program to Intelligence |
| Foundation | Windows: per-program card memory, processor, memory pressure, every second | Pressure and loan answers to Intelligence; observed peaks and re-probe requests to Genesis |
| Intelligence | Running programs: which is in front, which are background, programs that connect on 127.0.0.1:9978 | Intent, forecasts, offers and recalls to Foundation; learned per-program needs to Genesis |

Verified by one 76 s run in `shadow` on this PC (`out/suite-shadow-20261202.txt`): all six directions carried messages (Foundation to Intelligence 82, Intelligence to Foundation 31, the rest 1 to 2 each); a test program's five offers got four admissions and one refusal and its recall got an order; with the processor at 96% Foundation logged that it would hold back two background programs for the one in front and released them 12 s later; Genesis wrote a profile with three programs under the machine's identity. The suite cost 0.60% of one core.

Not verified: mode `on` (holding programs back for real) has not been run; no measurement shows the suite makes anything faster; the forecast and the 85% processor threshold are untuned guesses; the RTX 4080 still appears twice.

This build attaches from user mode. It loads nothing into the firmware or the kernel; section 9's exclusions stand until the owner lifts them.

## 14. The real firmware and kernel parts, in a virtual machine (2026-12-03)

Owner decision: build the real parts, in a VM first. Sources and scripts are in `vm/`; the VM is QEMU 8.2 with KVM and the OVMF UEFI firmware inside the WSL distro NoriOSBuild, 2 processors and 1 GB, running Ubuntu's 6.8.0-149 kernel. Logs: `out/vm-boot1-20261203.log`, `out/vm-boot2-20261203.log`.

| Part | What it really is | Where |
|---|---|---|
| Genesis | A UEFI program (Rust, `x86_64-unknown-uefi`) that the firmware starts before any operating system. It reads the processors, the memory map and the ACPI and SMBIOS tables from inside the firmware, reads the kernel part's report from the last boot, chooses this boot's settings, leaves them in a firmware variable and then loads and starts the kernel itself. | `vm/genesis-efi` |
| Foundation | A Linux kernel module. At load it reads Genesis's variable; it samples processors and memory at the rate Genesis chose; it takes intent from Intelligence through `/dev/trinity`; while the program with the deadline is short it lowers the background programs' priority inside the scheduler and restores it after; it writes its report into the firmware's store. | `vm/foundation-kmod` |
| Intelligence | A program that declares which process has a frame deadline and which are background, and measures the result. | `vm/intelligence` |

What the two boots show:

- Firmware to kernel: Genesis handed over boot 1 with `sample_ms=100` ("no report from an earlier boot"); the module logged "Genesis handed over boot 1; sampling every 100 ms".
- Kernel to firmware, across a power-off: the module wrote its report (555 samples, 468 of them short, 24 holds). On boot 2 Genesis read it back, reported `last_holds=24`, chose `sample_ms=50` ("last boot was under pressure"), and the module sampled every 50 ms.
- Programs to kernel and the effect, deadline program working 10 ms of every 16.7 ms beside 6 background programs on 2 processors, 480 frames per case:

| Case | Boot 1 late frames | Boot 1 median / p99 | Boot 2 late frames | Boot 2 median / p99 |
|---|---|---|---|---|
| alone | 0 | 9.96 / 10.93 ms | 0 | 9.75 / 10.56 ms |
| shadow (decides, logs) | 480 | 33.95 / 46.56 ms | 480 | 34.85 / 47.83 ms |
| on (acts) | 3 | 10.02 / 13.35 ms | 1 | 9.85 / 12.24 ms |
| shadow again | 480 | 34.01 / 46.56 ms | 480 | 34.11 / 46.19 ms |
| on again | 2 | 9.97 / 12.50 ms | 2 | 9.82 / 12.73 ms |

Limits of this result:

- The gain is what lowering six busy programs to nice 15 does; `nice` by hand would do the same. What the suite adds is that nobody had to do it by hand and that it is undone when the pressure ends. The background programs' lost throughput was not measured.
- The workload is synthetic and the VM has no graphics card, so nothing here is about card memory or lending.
- The kernel part is for Linux. A Windows kernel driver is a separate piece of work and needs the Windows Driver Kit and a Windows VM.
- The module is unsigned and the VM's firmware has Secure Boot off (`secure_boot=-1`: the variable is absent). Running either part on the real PC under Secure Boot needs signing; not attempted.
- Foundation's report is only visible to Genesis after a reboot, and Genesis's one decision so far is the sampling rate.
- One harmless error in the log: the init script reads the report through efivarfs, which was mounted before the variable existed.

## 15. Trinity inside Nori OS, in a virtual machine (2026-12-03)

Owner choice: put the real parts into Nori OS. Codex owns Nori OS's kernel, runtime and boot lanes (owner, 2026-11-23), so nothing under `C:\Nori\nori-os` was edited. `vm/noriOS/make-image.sh` makes a copy of the Nori OS USB image (`nori-os-usb-v0.img`, SHA-256 c70d22f6...9e6c, checked before and after: unchanged) as `/root/trinity-vm/noriOS/nori-os-trinity.img` in WSL NoriOSBuild (8 GiB sparse, 1.3 GB used, SHA-256 df6d2a4b...3f9b). Owner-approved download for it: Ubuntu's two header packages for the image's kernel 6.8.0-147 (17.6 MB, SHA-256 checked against Ubuntu's index), unpacked in the build distro only.

What changes in the copy:

- Firmware: Genesis is the image's first UEFI program (`\EFI\BOOT\BOOTX64.EFI`; the original is kept beside it as `BOOTX64.EFI.nori-original`). When there is no test kernel on the volume it starts the image's own boot chain, `\EFI\ubuntu\shimx64.efi`, then GRUB, then Linux 6.8.0-147, unchanged.
- Kernel: the Foundation module built for 6.8.0-147, in `/lib/modules/6.8.0-147-generic/updates/trinity/`, loaded at every boot through `/etc/modules-load.d/trinity.conf`. Its default is shadow mode (decides and logs, acts only when Intelligence switches it on).
- Programs: the trial program and a systemd unit that runs it 45 s after boot, only while `/etc/trinity/run-test` exists (it does in this test copy), and then powers off.

Two boots with `vm/noriOS/run.sh` (q35, KVM, 4 processors, 3 GB, the image opened with snapshot=on), the first with an empty firmware store. Logs: `out/noriOS-boot1-20261203.log`, `out/noriOS-boot2-20261203.log`.

- Nori OS still boots and her kiosk window still comes up on both boots (`NORI_USB_BOOT_WINDOW_OK`, the same marker the image's own test uses; `cloud-init=disabled`).
- Firmware to kernel: boot 1 handed over `sample_ms=100`; the module, loaded by Ubuntu's own kernel, logged "Genesis handed over boot 1; sampling every 100 ms".
- Kernel to firmware: boot 2's Genesis read the report (`last_samples=1201`, `last_holds=48`, `last_intelligence_seen=1`), chose `sample_ms=50`, and the module sampled at 50 ms.
- Effect, 12 background programs on 4 processors beside her window, 480 frames per case:

| Case | Boot 1 late / median / p99 | Boot 2 late / median / p99 |
|---|---|---|
| alone | 0 / 10.60 / 14.93 ms | 0 / 10.77 / 15.19 ms |
| shadow | 474 / 55.56 / 84.81 ms | 478 / 58.63 / 84.50 ms |
| on | 6 / 10.35 / 17.11 ms | 3 / 10.55 / 15.58 ms |
| shadow again | 476 / 57.76 / 79.67 ms | 478 / 57.68 / 85.72 ms |
| on again | 5 / 10.12 / 16.75 ms | 4 / 10.45 / 16.45 ms |

Limits:

- Same as section 14: the effect is what lowering the background programs to nice 15 does, on a synthetic workload; their lost throughput was not measured.
- Her window here is the interface only (no bridge, model or voice: the image's own milestone), so the deadline program is the trial program, not Nori herself. Telling Foundation which of her processes have deadlines is the next real step.
- The module is unsigned and Secure Boot is off in this VM. On a PC with Secure Boot on, the firmware would refuse to start the unsigned Genesis, and the kernel would refuse the unsigned module under lockdown. Signing (or enrolling a key with MOK) is needed before the USB stick could carry this. Not attempted.
- Not written to any USB stick and not tried on real hardware.

## 16. Foundation knows Nori's own processes (2026-12-03)

Owner request: "make Foundation know Nori's own processes". Same Nori OS copy and VM as section 15 (copy now SHA-256 916e43a3...ecd2; original still c70d22f6...9e6c). Logs: `out/noriOS-nori-boot1-20261203.log`, `out/noriOS-nori-boot2-20261203.log`.

What changed:

- Foundation (kernel) takes two new lines on `/dev/trinity`: `nori <pids>` (the whole current list of Nori's processes) and `background-set <pids>` (the whole current list of busy non-Nori processes; anything dropped is released). A process on Nori's list is never held back, even if it is also named as background. Holding back now lowers every thread of a process, not only its first. Its report carries `nori_seen`, which Genesis passes on as `last_nori_seen`. The old `deadline`/`background`/`clear` lines still work (the section 14 VM test was rerun: `out/vm-regress-after-nori-20261203.log`, late frames 479 shadow / 3-4 on).
- Intelligence for Nori OS is a new service, `trinity-nori` (`vm/intelligence/trinity-nori.c`, unit `vm/noriOS/trinity-nori.service`, config `vm/noriOS/nori.conf`). Once a second it lists Nori's processes (every process of the user `nori`, plus her systemd units) and the non-Nori processes that WANT at least 20% of a processor (running plus waiting time, from schedstat), kept on the list for 10 s.
- The cgroup half. Nice only counts against processes in the same cgroup; the kernel shares time between sibling cgroups by `cpu.weight` first, and a module cannot change that. So Foundation decides and holds (nice), and Intelligence reads Foundation's held list each second and gives the cgroup branch the held process is in, just below where it meets Nori's, `cpu.weight` 1, restoring it when Foundation releases. It never lowers a branch that contains any of Nori's processes (path logic unit-checked, 7 cases).

The first attempt (without demand measurement and without the cgroup half) showed both problems: held programs got less than 20% of a processor, looked idle and were released (347 holds in two minutes), and with nice alone Nori's waiting stayed at 2.2 s per second in shadow and on alike.

Result. Nori in the guest is cage + Electron + their helpers, 13-14 processes, 83-85 threads, all as the user `nori`; her window renders in software, so she uses about 3.5 of the 4 processors on her own. Beside 12 busy programs, 15 s per case, her threads summed:

| Case | Boot 1 processor / waiting (s per s) | Boot 2 processor / waiting (s per s) |
|---|---|---|
| alone | 3.66 / 0.36 | 3.49 / 0.50 |
| shadow | 1.57 / 2.36 | 1.60 / 2.43 |
| on | 2.92 / 0.99 | 3.05 / 0.95 |
| shadow again | 1.57 / 2.40 | 1.59 / 2.45 |
| on again | 2.93 / 0.88 | 2.96 / 1.60 |

While acting, all 12 busy programs were at nice 15 and all of Nori's processes at 0; holds were 60-61 per boot (steady). Boot 2's Genesis read `last_nori_seen=1` and `last_holds=60` and chose 50 ms.

Limits:

- In this image Nori runs in her login session (`/user.slice/...`), and the busy programs in a system service, so the branch lowered was the whole `/system.slice`: every system service had weight 1 while Foundation held them. Restored each time, but on a real system that also slows things like the journal and network services during pressure. Narrower would be to run her inside a dedicated slice and lower only sibling branches of it; not done.
- "Nori" here is her window only (the image has no bridge, model or voice yet). Her later processes count automatically if they run as the user `nori`.
- The busy programs' lost throughput was not measured; still a synthetic load; still in a VM, unsigned, Secure Boot off.

## 17. The memory guard, Windows suite, watch-only (2026-12-03)

Owner choice after "does it make Nori better": not yet, because her real failures are memory (a model leaving ~0.5 GB free; her image runtime left behind holding 12-14 GB). The guard is `crates/trinity-suite/src/memguard.rs`, run by Foundation every second; it shows on the panel and logs each episode to `%LOCALAPPDATA%\UniMemoryTrinity\memory-guard.jsonl`. It only recommends, in every mode: nothing stops or pauses a process.

- Levels: physical memory and commit; tight below 4 GB free, critical below 1.5 GB. A forecast from the last 30 s says when free memory will reach critical if it is falling at least 20 MB/s.
- Who is whose, from parent links (checked against start times, since Windows reuses process numbers) and program paths: her running app's tree (`Nori.exe` under `C:\Program Files\Nori` and its descendants); her programs running without her app (her paths `C:\Program Files\Nori`, `C:\Nori`, `NoriSuite`, or `llama-server`); everything else.
- What it would ask, biggest relief first: stop her programs left outside her app (over 512 MB); whether big background programs (over 1.5 GB) can be closed, never the program in front, OBS, the system's own or the owner's tools; if only she is left, that her biggest model server is what a smaller model would free; if she is not running, that her model needs the memory to start.
- Tests: 3 new unit tests (roles including a reused parent number, recommendation order and exclusions, levels and forecast); suite 10/10.

First run on the PC, 25 s in shadow (`out/memguard-shadow-20261203.txt`): memory critical, 0.6-1.2 GB free of 31.1 GB, commit 11.6 GB free. Nori not running. It found a ComfyUI `python.exe` (PID 9556, `C:\Nori\...\ComfyUI_windows_portable`, port 8188, started 16:30 through `nohup`, not by her app, which uses port 18188) holding 13.7 GB, classed it as hers outside her app and put stopping it first. `victory.exe` (26.2 GB) was in front and was correctly not named. Nothing was stopped. Suite cost in that run 3.3-4.7% of one core, up from 0.6%: the per-program scan opens every process every 5 s; not yet optimised.

Not done: acting (stopping or pausing needs the owner's approval per step, and a way to ask him from the panel or Nori); telling Nori herself, so she can warn before loading a model; a run across a real low-memory episode with her running.
