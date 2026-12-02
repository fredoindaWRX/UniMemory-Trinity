//! Trinity Foundation observer: read-only sampling of GPU memory, GPU
//! engine use and memory pressure, per process, from Windows performance
//! counters. It changes nothing about any process, and needs no elevation.
//!
//! Usage: `trinity-foundation [--seconds N] [--interval-ms M] [--top K] [--out file.jsonl]`
//!        `trinity-foundation calibrate <samples.csv> <value-column> <group,columns> [run-column]`
//!
//! Output is one JSON object per line: samples, then a final summary with
//! the observer's own CPU cost.

mod calibrate;
mod instance;

#[cfg(windows)]
mod pdh;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::io::Write;
    use std::process::ExitCode;

    let mut args = std::env::args().skip(1).peekable();
    if args.peek().map(String::as_str) == Some("calibrate") {
        return calibrate_command(args.skip(1).collect());
    }
    let (mut seconds, mut interval_ms, mut top, mut out_path) = (10u64, 1000u64, 12usize, None);
    while let Some(arg) = args.next() {
        let mut number = |target: &mut u64| match args.next().and_then(|v| v.parse().ok()) {
            Some(v) => {
                *target = v;
                true
            }
            None => false,
        };
        let ok = match arg.as_str() {
            "--seconds" => number(&mut seconds),
            "--interval-ms" => number(&mut interval_ms) && interval_ms >= 50,
            "--top" => {
                let mut v = top as u64;
                let ok = number(&mut v);
                top = v as usize;
                ok
            }
            "--out" => {
                out_path = args.next();
                out_path.is_some()
            }
            _ => false,
        };
        if !ok {
            eprintln!("usage: trinity-foundation [--seconds N] [--interval-ms M>=50] [--top K] [--out file.jsonl]");
            return ExitCode::from(2);
        }
    }
    let mut sink: Box<dyn Write> = match &out_path {
        Some(path) => match std::fs::File::create(path) {
            Ok(f) => Box::new(std::io::BufWriter::new(f)),
            Err(e) => {
                eprintln!("cannot create {path}: {e}");
                return ExitCode::FAILURE;
            }
        },
        None => Box::new(std::io::stdout().lock()),
    };
    let mut observer = match pdh::Observer::open() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("cannot open performance counters: {e}");
            return ExitCode::FAILURE;
        }
    };
    let started = std::time::Instant::now();
    let cpu_before = pdh::own_cpu_ms();
    let mut samples = 0u64;
    // Utilisation is a rate, so the first collection only primes it.
    observer.collect();
    while started.elapsed().as_secs() < seconds {
        std::thread::sleep(std::time::Duration::from_millis(interval_ms));
        let sample = observer.sample(started.elapsed().as_millis() as u64, top);
        let _ = writeln!(sink, "{}", serde_json::to_string(&sample).expect("sample serializes"));
        samples += 1;
    }
    let wall_ms = started.elapsed().as_millis() as u64;
    let observer_cpu_ms = pdh::own_cpu_ms() - cpu_before;
    let summary = trinity_protocol::observe::ObserverSummary {
        samples,
        wall_ms,
        observer_cpu_ms,
        observer_core_percent: 100.0 * observer_cpu_ms / wall_ms.max(1) as f64,
    };
    let _ = writeln!(sink, "{}", serde_json::json!({ "summary": summary }));
    let _ = sink.flush();
    eprintln!(
        "{samples} samples in {wall_ms} ms; observer used {observer_cpu_ms:.1} ms CPU ({:.3}% of one core)",
        summary.observer_core_percent
    );
    ExitCode::SUCCESS
}

/// Held-out check of step bounds learned from recorded benchmark samples.
#[cfg(windows)]
fn calibrate_command(args: Vec<String>) -> std::process::ExitCode {
    let (Some(path), Some(value), Some(groups)) = (args.first(), args.get(1), args.get(2)) else {
        eprintln!("usage: trinity-foundation calibrate <samples.csv> <value-column> <group,columns> [run-column]");
        return std::process::ExitCode::from(2);
    };
    let run_column = args.get(3).map_or("run", String::as_str);
    let groups: Vec<&str> = groups.split(',').filter(|g| !g.is_empty()).collect();
    let report = std::fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|text| calibrate::analyse(&text, run_column, &groups, value));
    match report {
        Ok(r) => {
            println!("source: {path}");
            println!(
                "value: {value}; {} groups by {:?}; {} training samples; run {} held out",
                r.groups, groups, r.train_samples, r.held_out_run
            );
            println!("{:<10} {:>8} {:>9} {:>10} {:>12} {:>10}", "bound", "tested", "exceeded", "covered%", "worst/bound", "bound/med");
            for c in &r.coverage {
                println!(
                    "{:<10} {:>8} {:>9} {:>10.2} {:>12.2} {:>10.2}",
                    c.rule,
                    c.test_samples,
                    c.exceeded,
                    100.0 * (1.0 - c.exceeded as f64 / c.test_samples.max(1) as f64),
                    c.worst_ratio,
                    c.pessimism
                );
            }
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("calibrate: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("trinity-foundation reads Windows performance counters only");
}
