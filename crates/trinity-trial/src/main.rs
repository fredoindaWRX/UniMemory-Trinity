//! Two-application trial of recall-schedulable lending (roadmap phase 4).
//!
//! Three roles, each its own process, all on one graphics card:
//!
//! - `lender`: a 60-per-second workload that keeps buffers in the card's
//!   memory. Some it can lend. At intervals it needs all of them at once (a
//!   "burst", as at a scene change) inside a deadline.
//! - `borrower`: works through a data set chunk by chunk. A chunk kept in
//!   the card's memory is fast; one that is not is sent from the PC's memory
//!   every time, which is slow. More card memory means more work done.
//! - `run`: the coordinator. Starts the two, decides which loans are made,
//!   passes memory from one to the other and back, and writes the results.
//!
//! Cases: `alone` (lender only), `idle` (lender with a coordinator and
//! nobody to lend to), `windows` (both take all they want and Windows
//! sorts it out), `naive` (every loan that fits its own deadline is made)
//! and `trinity` (a loan is made only if all loans recalled together can
//! still be restored in time).
//!
//! The roles talk in JSON lines over the children's standard input and
//! output. Nothing here touches any other program.

#[cfg(windows)]
mod gpu;

#[cfg(not(windows))]
fn main() {
    eprintln!("trinity-trial needs Windows and Direct3D 12");
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let mut args = std::env::args().skip(1);
    let role = args.next().unwrap_or_default();
    let options = trial::Args::parse(args);
    let done = match role.as_str() {
        "lender" => trial::lender(&options),
        "borrower" => trial::borrower(&options),
        "run" => trial::run(&options),
        _ => Err("usage: trinity-trial run [--cases alone,idle,windows,naive,trinity] [--runs 3] [--seconds 30] [--warmup 8] \
                  [--burst-every 3] [--deadline-ms 250] [--chunk-mb 256] [--lendable 16] [--retained 4] [--headroom-mb 768] \
                  [--base-max N] [--tier simultaneous|any] [--adapter 4080] [--out folder]"
            .to_owned()),
    };
    match done {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("trinity-trial {role}: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
mod trial {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io::{BufRead, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use serde_json::{json, Value};
    use trinity_protocol::proof::{Loan, LoanBook, Platform, RecoveryPath, Resource, Step, StepKind, Tier};
    use trinity_protocol::ResourceKind;

    use crate::gpu::{Gpu, Runner};

    const FRAME_MS: f64 = 1000.0 / 60.0;

    pub struct Args(BTreeMap<String, String>);

    impl Args {
        pub fn parse(args: impl Iterator<Item = String>) -> Args {
            let mut map = BTreeMap::new();
            let mut args = args.peekable();
            while let Some(key) = args.next() {
                if let Some(key) = key.strip_prefix("--") {
                    map.insert(key.to_owned(), args.next().unwrap_or_default());
                }
            }
            Args(map)
        }

        fn text(&self, key: &str, default: &str) -> String {
            self.0.get(key).cloned().unwrap_or_else(|| default.to_owned())
        }

        fn number(&self, key: &str, default: f64) -> f64 {
            self.0.get(key).and_then(|v| v.parse().ok()).unwrap_or(default)
        }

        fn count(&self, key: &str, default: usize) -> usize {
            self.number(key, default as f64).max(0.0) as usize
        }
    }

    fn say(v: Value) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{v}");
        let _ = out.flush();
    }

    /// What the coordinator writes to this process, line by line.
    fn inbox() -> Receiver<Value> {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if tx.send(v).is_err() {
                        break;
                    }
                }
            }
        });
        rx
    }

    fn ms(since: Instant) -> f64 {
        since.elapsed().as_secs_f64() * 1000.0
    }

    /// Nearest-rank quantile; 0 for no values.
    fn quantile(values: &mut [f64], q: f64) -> f64 {
        if values.is_empty() {
            return 0.0;
        }
        values.sort_by(|a, b| a.total_cmp(b));
        let rank = ((q * values.len() as f64).ceil() as usize).clamp(1, values.len());
        values[rank - 1]
    }

    fn ids_of(v: &Value) -> Vec<usize> {
        v.as_array().map(|a| a.iter().filter_map(|i| i.as_u64()).map(|i| i as usize).collect()).unwrap_or_default()
    }

    // ---------------------------------------------------------------- lender

    pub fn lender(a: &Args) -> Result<(), String> {
        let adapter = a.text("adapter", "4080");
        let chunk = (a.count("chunk-mb", 256) as u64) << 20;
        let frame_copy = ((a.count("frame-copy-mb", 64) as u64) << 20).min(chunk);
        let retained = a.count("retained", 4).max(2);
        let lendable = a.count("lendable", 16);
        let deadline_ms = a.number("deadline-ms", 250.0);
        let (seconds, warmup, every) = (a.number("seconds", 30.0), a.number("warmup", 8.0), a.number("burst-every", 3.0));
        let coordinated = a.text("mode", "windows") == "coord";
        let raw_path = a.text("raw", "");
        let inbox = inbox();
        let clock = Instant::now();
        let stop = Arc::new(AtomicBool::new(false));

        // The 60-per-second work: a copy between buffers it never lends.
        let (framing, frames_ready) = channel::<Result<(), String>>();
        let frames = {
            let (stop, adapter) = (stop.clone(), adapter.clone());
            std::thread::spawn(move || -> Result<Vec<(f64, f64)>, String> {
                let made = (|| {
                    let gpu = Gpu::open(&adapter)?;
                    let mut run = Runner::new(&gpu)?;
                    let (source, _) = gpu.source(chunk)?;
                    let mut kept = Vec::new();
                    for _ in 0..retained {
                        let buffer = gpu.buffer(chunk, false)?;
                        run.copy(&buffer, &source, chunk)?;
                        kept.push(buffer);
                    }
                    Ok::<_, String>((run, kept))
                })();
                let (mut run, kept) = match made {
                    Ok(made) => {
                        let _ = framing.send(Ok(()));
                        made
                    }
                    Err(e) => {
                        let _ = framing.send(Err(e.clone()));
                        return Err(e);
                    }
                };
                let (begin, period) = (Instant::now(), Duration::from_secs_f64(1.0 / 60.0));
                let mut out = Vec::new();
                let mut i = 0usize;
                while !stop.load(Ordering::Relaxed) {
                    let started = Instant::now();
                    run.copy(&kept[(i + 1) % retained], &kept[i % retained], frame_copy)?;
                    out.push((ms(clock), ms(started)));
                    i += 1;
                    if let Some(rest) = (begin + period.mul_f64(i as f64)).checked_duration_since(Instant::now()) {
                        std::thread::sleep(rest);
                    }
                }
                Ok(out)
            })
        };
        frames_ready.recv().map_err(|_| "the frame thread ended early".to_owned())??;

        // The buffers that can be lent, and what restores one.
        let gpu = Gpu::open(&adapter)?;
        let mut run = Runner::new(&gpu)?;
        let (source, _) = gpu.source(chunk)?;
        let scratch = gpu.buffer(chunk, false)?;
        let mut held: Vec<Option<_>> = Vec::new();
        for _ in 0..lendable {
            let buffer = gpu.buffer(chunk, false)?;
            run.copy(&buffer, &source, chunk)?;
            held.push(Some(buffer));
        }
        let restore = |run: &mut Runner| -> Result<_, String> {
            let buffer = gpu.buffer(chunk, false)?;
            run.copy(&buffer, &source, chunk)?;
            Ok(buffer)
        };

        let mut restore_bound_ms = 0.0;
        if coordinated {
            // Restores are timed when the coordinator says the other side is working.
            loop {
                let v = inbox.recv().map_err(|_| "coordinator gone before calibration")?;
                if v.get("calibrate").is_some() {
                    break;
                }
            }
            let mut times = Vec::new();
            for _ in 0..12 {
                let started = Instant::now();
                drop(restore(&mut run)?);
                times.push(ms(started));
            }
            restore_bound_ms = quantile(&mut times, 1.0) * 1.25;
            say(json!({ "ready": { "restore_bound_ms": restore_bound_ms, "restore_median_ms": quantile(&mut times, 0.5) } }));
        } else {
            say(json!({ "ready": {} }));
        }

        let begin = Instant::now();
        let measured_from = ms(clock) + warmup * 1000.0;
        let end = begin + Duration::from_secs_f64(seconds + warmup);
        let mut next_burst = begin + Duration::from_secs_f64(every);
        let mut lent: BTreeSet<usize> = BTreeSet::new();
        // (when on the clock, burst, buffer, was lent, ms from the burst's start until usable)
        let mut bursts: Vec<(f64, usize, usize, bool, f64)> = Vec::new();
        let mut burst = 0usize;
        let offer = |version: usize| say(json!({ "offer": { "ids": (0..lendable).collect::<Vec<_>>(), "version": version, "bytes": chunk, "deadline_ms": deadline_ms } }));
        if coordinated {
            offer(0);
        }
        'trial: loop {
            let now = Instant::now();
            if now >= end {
                break;
            }
            match inbox.recv_timeout(next_burst.min(end).saturating_duration_since(now)) {
                Ok(v) => {
                    if v.get("stop").is_some() {
                        break;
                    }
                    if let Some(ids) = v.get("lend") {
                        let ids = ids_of(ids);
                        for &id in &ids {
                            if let Some(slot) = held.get_mut(id) {
                                *slot = None;
                                lent.insert(id);
                            }
                        }
                        run.wait()?;
                        say(json!({ "lent": ids }));
                    }
                }
                Err(RecvTimeoutError::Disconnected) if coordinated => break,
                Err(_) => {
                    // With no coordinator the wait above may end at once.
                    std::thread::sleep(next_burst.min(end).saturating_duration_since(Instant::now()));
                    if Instant::now() >= end {
                        break;
                    }
                    // A burst: every lendable buffer is needed now.
                    let started = Instant::now();
                    let at = ms(clock);
                    if !lent.is_empty() {
                        say(json!({ "recall": lent.iter().collect::<Vec<_>>() }));
                    }
                    for (id, slot) in held.iter().enumerate() {
                        if let Some(buffer) = slot {
                            run.copy(&scratch, buffer, chunk)?;
                            bursts.push((at, burst, id, false, ms(started)));
                        }
                    }
                    while !lent.is_empty() {
                        let v = match inbox.recv_timeout(Duration::from_secs(30)) {
                            Ok(v) => v,
                            Err(_) => return Err("lent memory was not returned within 30 s".into()),
                        };
                        if v.get("stop").is_some() {
                            break 'trial;
                        }
                        let Some(ids) = v.get("returned") else { continue };
                        for id in ids_of(ids) {
                            if lent.remove(&id) {
                                held[id] = Some(restore(&mut run)?);
                                bursts.push((at, burst, id, true, ms(started)));
                            }
                        }
                    }
                    burst += 1;
                    next_burst = started + Duration::from_secs_f64(every);
                    if coordinated {
                        offer(burst);
                    }
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        let frames = frames.join().map_err(|_| "the frame thread panicked".to_owned())??;

        if !raw_path.is_empty() {
            let mut raw = String::from("kind,t_ms,burst,buffer,lent,ms\n");
            for (t, work) in &frames {
                raw += &format!("frame,{t:.3},,,,{work:.4}\n");
            }
            for (t, b, id, was_lent, took) in &bursts {
                raw += &format!("burst,{t:.3},{b},{id},{},{took:.4}\n", u8::from(*was_lent));
            }
            std::fs::write(&raw_path, raw).map_err(|e| format!("writing {raw_path}: {e}"))?;
        }
        let mut work: Vec<f64> = frames.iter().filter(|(t, _)| *t >= measured_from).map(|(_, w)| *w).collect();
        let counted: Vec<_> = bursts.iter().filter(|b| b.0 >= measured_from).collect();
        let mut took: Vec<f64> = counted.iter().map(|b| b.4).collect();
        let n_bursts = counted.iter().map(|b| b.1).collect::<BTreeSet<_>>().len();
        say(json!({ "result": {
            "restore_bound_ms": restore_bound_ms,
            "frames": work.len(),
            "frame_median_ms": quantile(&mut work, 0.5),
            "frame_p95_ms": quantile(&mut work, 0.95),
            "frame_p99_ms": quantile(&mut work, 0.99),
            "frame_max_ms": quantile(&mut work, 1.0),
            "frames_late": work.iter().filter(|w| **w > FRAME_MS).count(),
            "bursts": n_bursts,
            "burst_buffers": counted.len(),
            "burst_buffers_lent": counted.iter().filter(|b| b.3).count(),
            "burst_late": counted.iter().filter(|b| b.4 > deadline_ms).count(),
            "burst_median_ms": quantile(&mut took, 0.5),
            "burst_p95_ms": quantile(&mut took, 0.95),
            "burst_worst_ms": quantile(&mut took, 1.0),
        } }));
        Ok(())
    }

    // -------------------------------------------------------------- borrower

    pub fn borrower(a: &Args) -> Result<(), String> {
        let adapter = a.text("adapter", "4080");
        let chunk = (a.count("chunk-mb", 256) as u64) << 20;
        let dataset = a.count("dataset", 8).max(1);
        let mut target = a.count("resident", 0).min(dataset);
        let (seconds, warmup) = (a.number("seconds", 30.0), a.number("warmup", 8.0));
        let inbox = inbox();
        let gpu = Gpu::open(&adapter)?;
        let mut run = Runner::new(&gpu)?;
        let (source, mapped) = gpu.source(chunk)?;
        let scratch = gpu.buffer(chunk, false)?;
        let pattern = vec![0x5Au8; chunk as usize];
        let mut resident = Vec::new();
        // The newest request for a number of chunks kept on the card, to answer.
        let mut asked: Option<u64> = None;
        let mut announced = false;
        let mut begin: Option<Instant> = None;
        let (mut fast, mut slow, mut at) = (0u64, 0u64, 0usize);
        // The result is sent when the measured time is over; memory asked
        // back after that is still given back, until the coordinator says stop.
        let mut reported = false;
        loop {
            // Requests first: memory given back must not wait for work.
            loop {
                match inbox.try_recv() {
                    Ok(v) => {
                        if v.get("stop").is_some() {
                            return if reported { Ok(()) } else { finish(begin, warmup, fast, slow, resident.len()) };
                        }
                        if let Some(n) = v.get("resident").and_then(Value::as_u64) {
                            target = (n as usize).min(dataset);
                            asked = v.get("seq").and_then(Value::as_u64);
                        }
                        if v.get("go").is_some() && begin.is_none() {
                            begin = Some(Instant::now());
                            (fast, slow) = (0, 0);
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(()),
                }
            }
            if resident.len() > target {
                resident.truncate(target);
                run.wait()?;
            } else if resident.len() < target {
                // One chunk at a time, so a newer request is seen in between.
                let buffer = gpu.buffer(chunk, false)?;
                run.copy(&buffer, &source, chunk)?;
                resident.push(buffer);
                continue;
            }
            if let Some(seq) = asked.take() {
                say(json!({ "resident_now": resident.len(), "seq": seq }));
            }
            if !announced {
                announced = true;
                say(json!({ "ready": { "resident": resident.len() } }));
            }
            // One chunk of work.
            if at < resident.len() {
                run.copy(&scratch, &resident[at], chunk)?;
                fast += 1;
            } else {
                // SAFETY: `mapped` is the upload buffer's `chunk` bytes, ours alone.
                unsafe { std::ptr::copy_nonoverlapping(pattern.as_ptr(), mapped, chunk as usize) };
                run.copy(&scratch, &source, chunk)?;
                slow += 1;
            }
            at = (at + 1) % dataset;
            if let Some(b) = begin {
                let t = b.elapsed().as_secs_f64();
                if t < warmup {
                    (fast, slow) = (0, 0);
                } else if t >= warmup + seconds && !reported {
                    reported = true;
                    finish(begin, warmup, fast, slow, resident.len())?;
                }
            }
        }
    }

    fn finish(begin: Option<Instant>, warmup: f64, fast: u64, slow: u64, resident: usize) -> Result<(), String> {
        let measured = begin.map_or(0.0, |b| b.elapsed().as_secs_f64() - warmup).max(1e-9);
        say(json!({ "result": {
            "chunks": fast + slow, "fast": fast, "slow": slow, "seconds": measured,
            "chunks_per_s": (fast + slow) as f64 / measured, "resident_at_end": resident,
        } }));
        Ok(())
    }

    // ----------------------------------------------------------- coordinator

    struct Peer {
        child: std::process::Child,
        to: std::process::ChildStdin,
    }

    impl Peer {
        fn start(role: &'static str, args: &[(&str, String)], tx: std::sync::mpsc::Sender<(&'static str, Value)>) -> Result<Peer, String> {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let mut command = std::process::Command::new(exe);
            command.arg(role);
            for (k, v) in args {
                command.arg(format!("--{k}")).arg(v);
            }
            let mut child = command
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .map_err(|e| format!("starting the {role}: {e}"))?;
            let out = child.stdout.take().ok_or("no pipe from the child")?;
            let to = child.stdin.take().ok_or("no pipe to the child")?;
            std::thread::spawn(move || {
                for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                    if let Ok(v) = serde_json::from_str::<Value>(&line) {
                        let _ = tx.send((role, v));
                    }
                }
                let _ = tx.send((role, json!({ "gone": true })));
            });
            Ok(Peer { child, to })
        }

        fn tell(&mut self, v: Value) {
            let _ = writeln!(self.to, "{v}");
            let _ = self.to.flush();
        }
    }

    impl Drop for Peer {
        fn drop(&mut self) {
            self.tell(json!({ "stop": true }));
            for _ in 0..50 {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// The next message from `who` that has `key`; others are dropped (none
    /// are in flight when this is used).
    fn expect(rx: &Receiver<(&'static str, Value)>, who: &str, key: &str, seconds: u64) -> Result<Value, String> {
        let until = Instant::now() + Duration::from_secs(seconds);
        loop {
            let (from, v) = rx
                .recv_timeout(until.saturating_duration_since(Instant::now()))
                .map_err(|_| format!("the {who} did not send '{key}' within {seconds} s"))?;
            if from == who && v.get("gone").is_some() {
                return Err(format!("the {who} ended before sending '{key}'"));
            }
            if from == who {
                if let Some(found) = v.get(key) {
                    return Ok(found.clone());
                }
            }
        }
    }

    /// This process's processor time so far, in ms.
    fn own_cpu_ms() -> f64 {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let (mut made, mut ended, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: writes the four structures given.
        if unsafe { GetProcessTimes(GetCurrentProcess(), &mut made, &mut ended, &mut kernel, &mut user) }.is_err() {
            return 0.0;
        }
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)) as f64;
        (ticks(kernel) + ticks(user)) / 10_000.0
    }

    fn running(names: &[&str]) -> Vec<String> {
        let Ok(out) = std::process::Command::new("tasklist").args(["/fo", "csv", "/nh"]).output() else { return Vec::new() };
        let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
        names.iter().filter(|n| text.contains(&format!("\"{}\"", n.to_lowercase()))).map(|n| (*n).to_owned()).collect()
    }

    struct Plan {
        adapter: String,
        chunk_mb: usize,
        retained: usize,
        lendable: usize,
        base: usize,
        deadline_ms: f64,
        seconds: f64,
        warmup: f64,
        every: f64,
        tier: Tier,
        safety_ms: f64,
    }

    /// Which of the offered loans are made, and the order they come back in.
    fn admit(case: &str, plan: &Plan, ids: &[usize], deadline_ms: f64, restore_ms: f64, release_ms: f64) -> Vec<usize> {
        // The borrower gives everything back in one step, so that time comes
        // off every loan's deadline; restores then queue on the card's link.
        let left = deadline_ms - release_ms;
        match case {
            "naive" => {
                if restore_ms + plan.safety_ms <= left {
                    ids.to_vec()
                } else {
                    Vec::new()
                }
            }
            "trinity" => {
                let platform = Platform {
                    resources: vec![Resource { name: "link:4080".into(), kind: ResourceKind::LinkBandwidth, capacity_bytes: None }],
                    safety_ms: plan.safety_ms,
                };
                let mut book = LoanBook::new(platform, plan.tier);
                for &id in ids {
                    let path = RecoveryPath { steps: vec![Step { resource: 0, kind: StepKind::Transfer, bound_ms: restore_ms }], backing: vec![] };
                    let _ = book.admit(Loan { id: id as u64, version: 1, deadline_ms: left, paths: vec![path] });
                }
                let mut order: Vec<(f64, usize)> =
                    book.certificate().entries.iter().map(|e| (e.starts.first().copied().unwrap_or(0.0), e.loan as usize)).collect();
                order.sort_by(|a, b| a.0.total_cmp(&b.0));
                order.into_iter().map(|(_, id)| id).collect()
            }
            _ => Vec::new(),
        }
    }

    fn one_case(case: &str, plan: &Plan, raw: &str) -> Result<Value, String> {
        let (tx, rx) = channel();
        let coordinated = matches!(case, "idle" | "naive" | "trinity");
        let with_borrower = matches!(case, "windows" | "naive" | "trinity");
        let dataset = plan.base + plan.lendable;
        let common = |more: Vec<(&'static str, String)>| {
            let mut v = vec![
                ("adapter", plan.adapter.clone()),
                ("chunk-mb", plan.chunk_mb.to_string()),
                ("seconds", plan.seconds.to_string()),
                ("warmup", plan.warmup.to_string()),
            ];
            v.extend(more);
            v
        };
        let cpu_before = own_cpu_ms();
        let started = Instant::now();

        let mut borrower = None;
        let mut release_ms = 0.0;
        if with_borrower {
            let resident = if case == "windows" { dataset } else { plan.base };
            let mut b = Peer::start("borrower", &common(vec![("dataset", dataset.to_string()), ("resident", resident.to_string())]), tx.clone())?;
            expect(&rx, "borrower", "ready", 180)?;
            if coordinated {
                // How long the borrower takes to give back everything it could be lent.
                let mut times = Vec::new();
                for round in 0..3u64 {
                    b.tell(json!({ "resident": dataset, "seq": round * 2 }));
                    expect(&rx, "borrower", "resident_now", 120)?;
                    let asked = Instant::now();
                    b.tell(json!({ "resident": plan.base, "seq": round * 2 + 1 }));
                    expect(&rx, "borrower", "resident_now", 120)?;
                    times.push(ms(asked));
                }
                release_ms = quantile(&mut times, 1.0) * 1.25;
            }
            borrower = Some(b);
        }
        let mut lender = Peer::start(
            "lender",
            &common(vec![
                ("mode", if coordinated { "coord" } else { "windows" }.to_owned()),
                ("retained", plan.retained.to_string()),
                ("lendable", plan.lendable.to_string()),
                ("deadline-ms", plan.deadline_ms.to_string()),
                ("burst-every", plan.every.to_string()),
                ("raw", raw.to_owned()),
            ]),
            tx.clone(),
        )?;
        drop(tx);
        if coordinated {
            // Restores are timed while the borrower is at work.
            lender.tell(json!({ "calibrate": true }));
        }
        let ready = expect(&rx, "lender", "ready", 180)?;
        let restore_ms = ready.get("restore_bound_ms").and_then(Value::as_f64).unwrap_or(0.0);
        if let Some(b) = borrower.as_mut() {
            b.tell(json!({ "go": true }));
        }

        let until = Instant::now() + Duration::from_secs_f64(plan.seconds + plan.warmup + 90.0);
        let (mut lender_result, mut borrower_result) = (None, None);
        let mut seq = 1000u64;
        let mut returning: Option<(u64, Vec<usize>)> = None;
        let mut order: Vec<usize> = Vec::new();
        let (mut rounds, mut lent_total) = (0u64, 0u64);
        while lender_result.is_none() || (with_borrower && borrower_result.is_none()) {
            let (from, v) = rx
                .recv_timeout(until.saturating_duration_since(Instant::now()))
                .map_err(|_| format!("case {case} did not finish in time"))?;
            if v.get("gone").is_some() {
                if (from == "lender" && lender_result.is_none()) || (from == "borrower" && borrower_result.is_none()) {
                    return Err(format!("the {from} ended without a result in case {case}"));
                }
                continue;
            }
            if let Some(r) = v.get("result") {
                if from == "lender" {
                    lender_result = Some(r.clone());
                    if let Some(b) = borrower.as_mut() {
                        b.tell(json!({ "stop": true }));
                    }
                } else {
                    borrower_result = Some(r.clone());
                }
            } else if let Some(offer) = v.get("offer") {
                let ids = ids_of(&offer["ids"]);
                let deadline = offer["deadline_ms"].as_f64().unwrap_or(plan.deadline_ms);
                order = if with_borrower { admit(case, plan, &ids, deadline, restore_ms, release_ms) } else { Vec::new() };
                rounds += 1;
                lent_total += order.len() as u64;
                lender.tell(json!({ "lend": order }));
            } else if let Some(lent) = v.get("lent") {
                if let Some(b) = borrower.as_mut() {
                    seq += 1;
                    b.tell(json!({ "resident": plan.base + ids_of(lent).len(), "seq": seq }));
                }
            } else if v.get("recall").is_some() {
                if let Some(b) = borrower.as_mut() {
                    seq += 1;
                    b.tell(json!({ "resident": plan.base, "seq": seq }));
                    returning = Some((seq, std::mem::take(&mut order)));
                }
            } else if let Some(now) = v.get("seq").and_then(Value::as_u64) {
                if returning.as_ref().is_some_and(|(wanted, _)| *wanted == now) {
                    let (_, ids) = returning.take().expect("checked");
                    lender.tell(json!({ "returned": ids }));
                }
            }
        }
        let wall_ms = ms(started);
        Ok(json!({
            "case": case,
            "lender": lender_result,
            "borrower": borrower_result,
            "coordinator": {
                "restore_bound_ms": restore_ms,
                "release_bound_ms": release_ms,
                "offers": rounds,
                "lent_per_offer": if rounds > 0 { lent_total as f64 / rounds as f64 } else { 0.0 },
                "cpu_ms": own_cpu_ms() - cpu_before,
                "wall_ms": wall_ms,
                "core_percent": 100.0 * (own_cpu_ms() - cpu_before) / wall_ms.max(1.0),
            },
        }))
    }

    pub fn run(a: &Args) -> Result<(), String> {
        let busy = running(&["victory.exe", "obs64.exe"]);
        if !busy.is_empty() && a.text("force", "") != "yes" {
            return Err(format!("{} is running: the trial fills the card's memory and would disturb it (--force yes to run anyway)", busy.join(", ")));
        }
        let cases: Vec<String> = a.text("cases", "alone,idle,windows,naive,trinity").split(',').map(|c| c.trim().to_owned()).filter(|c| !c.is_empty()).collect();
        if let Some(bad) = cases.iter().find(|c| !matches!(c.as_str(), "alone" | "idle" | "windows" | "naive" | "trinity")) {
            return Err(format!("unknown case '{bad}'"));
        }
        let runs = a.count("runs", 3).max(1);
        let chunk_mb = a.count("chunk-mb", 256).max(1);
        let (retained, lendable) = (a.count("retained", 4).max(2), a.count("lendable", 16).max(1));
        let headroom_mb = a.count("headroom-mb", 768);
        let gpu = Gpu::open(&a.text("adapter", "4080"))?;
        let (budget, _) = gpu.memory();
        let budget_mb = (budget >> 20) as usize;
        // The lender: what it keeps, what it can lend, one scratch. The borrower: one scratch.
        let fixed = retained + lendable + 2;
        let fits = budget_mb.saturating_sub(headroom_mb) / chunk_mb;
        let mut base = fits.saturating_sub(fixed);
        if let Some(most) = a.0.get("base-max").and_then(|v| v.parse::<usize>().ok()) {
            base = base.min(most);
        }
        if base < 2 {
            return Err(format!("the card's budget ({budget_mb} MB) leaves no room for the borrower at this size"));
        }
        let plan = Plan {
            adapter: a.text("adapter", "4080"),
            chunk_mb,
            retained,
            lendable,
            base,
            deadline_ms: a.number("deadline-ms", 250.0),
            seconds: a.number("seconds", 30.0),
            warmup: a.number("warmup", 8.0),
            every: a.number("burst-every", 3.0),
            tier: if a.text("tier", "simultaneous") == "any" { Tier::AnyRecallOrder } else { Tier::SimultaneousRecall },
            safety_ms: a.number("safety-ms", 1.0),
        };
        let out = a.text("out", "trial-out");
        std::fs::create_dir_all(&out).map_err(|e| format!("creating {out}: {e}"))?;
        println!("card: {}; budget {budget_mb} MB; chunk {chunk_mb} MB", gpu.name);
        println!(
            "lender keeps {retained} and can lend {lendable} chunks; borrower has a data set of {} chunks, {base} of them fit beside the lender",
            base + lendable
        );
        println!(
            "in case 'windows' both take everything: {} MB asked of a budget of {budget_mb} MB",
            (fixed + base + lendable) * chunk_mb
        );
        drop(gpu);

        // Case order shuffled within each round.
        let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64) | 1;
        let mut results: Vec<Value> = Vec::new();
        for round in 1..=runs {
            let mut order = cases.clone();
            for i in (1..order.len()).rev() {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                order.swap(i, (seed >> 33) as usize % (i + 1));
            }
            for case in &order {
                let raw = format!("{out}/raw-{case}-{round}.csv");
                eprintln!("round {round}: {case}");
                let mut r = one_case(case, &plan, &raw)?;
                r["round"] = json!(round);
                println!("{r}");
                results.push(r);
                // The card's memory is given back before the next case.
                std::thread::sleep(Duration::from_secs(2));
            }
        }
        std::fs::write(format!("{out}/results.jsonl"), results.iter().map(|r| format!("{r}\n")).collect::<String>())
            .map_err(|e| format!("writing results: {e}"))?;

        // Medians over the rounds, per case.
        let median = |case: &str, path: &[&str]| -> f64 {
            let mut v: Vec<f64> = results
                .iter()
                .filter(|r| r["case"] == case)
                .filter_map(|r| path.iter().fold(Some(r), |at, k| at.and_then(|at| at.get(k))).and_then(Value::as_f64))
                .collect();
            if v.is_empty() {
                f64::NAN
            } else {
                quantile(&mut v, 0.5)
            }
        };
        let total = |case: &str, path: &[&str]| -> f64 {
            results
                .iter()
                .filter(|r| r["case"] == case)
                .filter_map(|r| path.iter().fold(Some(r), |at, k| at.and_then(|at| at.get(k))).and_then(Value::as_f64))
                .sum()
        };
        let mut table = String::new();
        table += &format!(
            "{:<8} {:>9} {:>9} {:>9} {:>11} {:>9} {:>10} {:>11} {:>11} {:>9}\n",
            "case", "frame med", "frame p99", "frame max", "frames late", "lent/offer", "burst late", "burst worst", "chunks/s", "coord %"
        );
        for case in &cases {
            table += &format!(
                "{:<8} {:>9.2} {:>9.2} {:>9.2} {:>11} {:>9.1} {:>10} {:>11.1} {:>11.1} {:>9.3}\n",
                case,
                median(case, &["lender", "frame_median_ms"]),
                median(case, &["lender", "frame_p99_ms"]),
                median(case, &["lender", "frame_max_ms"]),
                format!("{}/{}", total(case, &["lender", "frames_late"]), total(case, &["lender", "frames"])),
                median(case, &["coordinator", "lent_per_offer"]),
                format!("{}/{}", total(case, &["lender", "burst_late"]), total(case, &["lender", "burst_buffers"])),
                median(case, &["lender", "burst_worst_ms"]),
                median(case, &["borrower", "chunks_per_s"]),
                median(case, &["coordinator", "core_percent"]),
            );
        }
        table += &format!(
            "\nmedians over {runs} rounds of {} s (after {} s warm-up); late frames and late burst buffers are totals; deadline {} ms; times in ms\n",
            plan.seconds, plan.warmup, plan.deadline_ms
        );
        print!("\n{table}");
        std::fs::write(format!("{out}/summary.txt"), &table).map_err(|e| format!("writing summary: {e}"))?;
        Ok(())
    }
}
