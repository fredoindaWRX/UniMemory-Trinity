//! Trinity Genesis: read-only platform discovery.
//!
//! Reads firmware tables the OS already exposes to any user-mode process
//! (ACPI, SMBIOS), the CPU cache topology, memory status and DXGI adapters,
//! and prints one JSON manifest. It writes nothing to firmware, drivers,
//! the registry or other processes, and needs no elevation.
//!
//! Usage: `trinity-genesis [--out <file>]`

mod tables;

#[cfg(windows)]
mod probe;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let mut out_path = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => out_path = args.next(),
            _ => {
                eprintln!("usage: trinity-genesis [--out <file>]");
                return std::process::ExitCode::from(2);
            }
        }
    }
    let manifest = probe::discover();
    let json = serde_json::to_string_pretty(&manifest).expect("manifest serializes");
    match out_path {
        Some(path) => {
            if let Err(e) = std::fs::write(&path, &json) {
                eprintln!("cannot write {path}: {e}");
                return std::process::ExitCode::FAILURE;
            }
            eprintln!("wrote {path}");
        }
        None => println!("{json}"),
    }
    for gap in &manifest.gaps {
        eprintln!("gap: {gap}");
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(not(windows))]
fn main() {
    eprintln!("trinity-genesis probes Windows interfaces only");
}
