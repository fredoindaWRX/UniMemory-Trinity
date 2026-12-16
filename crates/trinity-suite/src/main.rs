//! UniMemory Trinity, the suite: one program, three layers that talk.
//!
//! Genesis is attached to the firmware, Foundation to the operating system,
//! Intelligence to the running programs. Each keeps its own section of one
//! shared model and sends the other two what they need.
//!
//! This build attaches from user mode: Genesis reads what the firmware
//! publishes, Foundation reads and steers through documented Windows calls.
//! It loads nothing into the firmware or the kernel.

#[cfg(windows)]
mod bus;
#[cfg(windows)]
mod foundation;
#[cfg(windows)]
mod genesis;
#[cfg(windows)]
mod intelligence;
mod memguard;
#[cfg(windows)]
mod panel;
#[cfg(windows)]
mod win;

#[cfg(windows)]
#[path = "../../trinity-foundation/src/instance.rs"]
#[allow(dead_code)]
mod instance;
#[cfg(windows)]
#[path = "../../trinity-foundation/src/pdh.rs"]
#[allow(dead_code)]
mod pdh;
#[cfg(windows)]
#[path = "../../trinity-genesis/src/probe.rs"]
#[allow(dead_code)]
mod probe;
#[cfg(windows)]
#[path = "../../trinity-genesis/src/tables.rs"]
#[allow(dead_code)]
mod tables;

const APP_PORT: u16 = 9978;
const PANEL_PORT: u16 = 9979;

const USAGE: &str = "trinity run [--mode off|shadow|on] [--seconds N]   start the suite (default: shadow)
trinity status                                     what a running suite knows, as JSON

off     the layers observe and talk; nothing is decided
shadow  decisions are made and logged, nothing is changed
on      background programs are held back while the program in front is short
        of something, and released after; loans are admitted

Panel: http://127.0.0.1:9979   Programs connect on 127.0.0.1:9978 (JSON lines)";

#[cfg(windows)]
fn status() -> Result<(), String> {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", PANEL_PORT)).map_err(|_| "no suite is running on this PC".to_owned())?;
    stream.write_all(b"GET /state HTTP/1.1\r\nHost: localhost\r\n\r\n").map_err(|e| e.to_string())?;
    let mut text = String::new();
    stream.read_to_string(&mut text).map_err(|e| e.to_string())?;
    println!("{}", text.split_once("\r\n\r\n").map_or("", |t| t.1));
    Ok(())
}

#[cfg(windows)]
fn run(args: &[String]) -> Result<(), String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    let mode: &'static str = match value("--mode").as_deref() {
        None | Some("shadow") => "shadow",
        Some("off") => "off",
        Some("on") => "on",
        Some(other) => return Err(format!("unknown mode '{other}'")),
    };
    let seconds: Option<f64> = value("--seconds").map(|s| s.parse().map_err(|_| "--seconds takes a number".to_owned())).transpose()?;
    let data = std::path::PathBuf::from(std::env::var("LOCALAPPDATA").map_err(|_| "LOCALAPPDATA is not set".to_owned())?).join("UniMemoryTrinity");
    std::fs::create_dir_all(&data).map_err(|e| format!("{}: {e}", data.display()))?;

    let (bus, [to_genesis, to_foundation, to_intelligence]) = bus::Bus::new(mode);
    // One suite per PC: the panel's port is the lock.
    panel::serve(bus.clone(), PANEL_PORT).map_err(|e| format!("port {PANEL_PORT}: {e} (is the suite already running?)"))?;
    eprintln!("UniMemory Trinity, mode {mode}. Panel: http://127.0.0.1:{PANEL_PORT}  Ctrl+C stops it.");

    win::watch_ctrl_c();
    // Genesis stops last, so it can keep what the others hand it on the way out.
    let (stop, stop_genesis) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let genesis = {
        let (bus, stop) = (bus.clone(), stop_genesis.clone());
        let data = data.clone();
        std::thread::spawn(move || genesis::run(bus, to_genesis, data, stop))
    };
    let foundation = {
        let (bus, stop, data) = (bus.clone(), stop.clone(), data.clone());
        std::thread::spawn(move || foundation::run(bus, to_foundation, mode, &data, stop))
    };
    let intelligence = {
        let (bus, stop) = (bus.clone(), stop.clone());
        std::thread::spawn(move || intelligence::run(bus, to_intelligence, APP_PORT, stop))
    };

    let started = Instant::now();
    while !win::stop_asked() && seconds.is_none_or(|s| started.elapsed().as_secs_f64() < s) {
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.store(true, Ordering::Relaxed);
    let _ = foundation.join();
    let _ = intelligence.join();
    std::thread::sleep(Duration::from_millis(700));
    stop_genesis.store(true, Ordering::Relaxed);
    let _ = genesis.join();
    let end = bus.snapshot();
    eprintln!("stopped after {:.0} s; messages between layers: {}", bus.seconds(), end["traffic"]);
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(windows)]
    let result = match args.first().map(String::as_str) {
        Some("run") => run(&args[1..]),
        Some("status") => status(),
        _ => {
            println!("{USAGE}");
            Ok(())
        }
    };
    #[cfg(not(windows))]
    let result: Result<(), String> = {
        let _ = (&args, APP_PORT, PANEL_PORT);
        println!("{USAGE}");
        Err("this build of the suite attaches to Windows".into())
    };
    if let Err(e) = result {
        eprintln!("trinity: {e}");
        std::process::exit(1);
    }
}
