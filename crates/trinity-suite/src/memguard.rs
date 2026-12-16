//! The memory guard. Nori has died more than once because the PC ran out of
//! memory: a model that left half a gigabyte free, or a leftover image runtime
//! of hers holding 12-14 GB after her app was gone. The guard watches for
//! that, every second for the PC's memory and every five seconds per
//! program, and says what it would do and why.
//!
//! It only recommends, in every mode. Stopping or pausing a program is for
//! the owner to approve; nothing here changes a process.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;

use serde_json::{json, Value};

use crate::win::{MemoryStatus, Process};

const GB: u64 = 1 << 30;
const MB: u64 = 1 << 20;
/// Below this much free (physical or commit) the PC is tight: about what
/// Nori's model needs free to start.
pub const TIGHT: u64 = 4 * GB;
/// Below this she has died before (0.5-1.5 GB left).
pub const CRITICAL: u64 = 3 * GB / 2;
/// A program this big is worth naming.
const BIG: u64 = 1536 * MB;
/// A Nori program outside her app this big is worth naming.
const STRAY: u64 = 512 * MB;
const CALM_SECONDS: f64 = 30.0;

/// Programs the guard never suggests stopping: the system's own, the stream,
/// and the tools the owner works in.
const NEVER: [&str; 22] = [
    "system", "registry", "memory compression", "csrss", "dwm", "explorer", "winlogon", "lsass", "services", "svchost", "audiodg", "obs64", "trinity",
    "searchhost", "shellexperiencehost", "startmenuexperiencehost", "msmpeng", "claude", "chatgpt", "codex", "code", "windowsterminal",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    /// Started by her running app.
    Nori,
    /// One of her programs or runtimes, running without her app having started it.
    NoriOutside,
    Other,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Role::Nori => "nori",
            Role::NoriOutside => "nori-outside-her-app",
            Role::Other => "other",
        }
    }
}

fn bare(name: &str) -> String {
    name.to_ascii_lowercase().trim_end_matches(".exe").to_owned()
}

/// Her own program, her runtimes or her models, by where they live.
pub fn nori_family(p: &Process) -> bool {
    let path = p.path.to_ascii_lowercase().replace('/', "\\");
    bare(&p.name) == "llama-server"
        || path.starts_with("c:\\program files\\nori\\")
        || path.starts_with("c:\\nori\\")
        || path.contains("\\norisuite\\")
        || path.contains("\\appdata\\local\\programs\\nori\\")
}

fn is_nori_app(p: &Process) -> bool {
    bare(&p.name) == "nori" && nori_family(p)
}

/// Who each process belongs to: her running app's tree, one of her programs
/// left running without it, or something else.
pub fn classify(procs: &[Process]) -> BTreeMap<u32, Role> {
    let by_pid: BTreeMap<u32, &Process> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut roles = BTreeMap::new();
    for p in procs {
        // Walk up the parents while each one really is the parent (it started
        // earlier: Windows reuses process numbers).
        let mut cur = p;
        let mut hers = is_nori_app(p);
        for _ in 0..32 {
            if hers {
                break;
            }
            match by_pid.get(&cur.parent) {
                Some(parent) if parent.pid != cur.pid && (parent.created == 0 || cur.created == 0 || parent.created <= cur.created) => {
                    hers = is_nori_app(parent);
                    cur = parent;
                }
                _ => break,
            }
        }
        let role = if hers {
            Role::Nori
        } else if nori_family(p) {
            Role::NoriOutside
        } else {
            Role::Other
        };
        roles.insert(p.pid, role);
    }
    roles
}

pub fn level(free: u64) -> &'static str {
    if free < CRITICAL {
        "critical"
    } else if free < TIGHT {
        "tight"
    } else {
        "ok"
    }
}

fn worse(a: &'static str, b: &'static str) -> &'static str {
    let rank = |l| match l {
        "critical" => 2,
        "tight" => 1,
        _ => 0,
    };
    if rank(b) > rank(a) { b } else { a }
}

/// Seconds until free memory reaches CRITICAL at the rate of the samples
/// (seconds, bytes free), if it is falling fast enough to matter.
pub fn seconds_to_critical(history: &VecDeque<(f64, u64)>) -> Option<f64> {
    if history.len() < 5 {
        return None;
    }
    let n = history.len() as f64;
    let (mt, mb) = history.iter().fold((0.0, 0.0), |(t, b), (ht, hb)| (t + ht / n, b + *hb as f64 / n));
    let (mut cov, mut var) = (0.0, 0.0);
    for (t, b) in history {
        cov += (t - mt) * (*b as f64 - mb);
        var += (t - mt) * (t - mt);
    }
    let slope = if var > 0.0 { cov / var } else { 0.0 };
    let last = history.back()?.1 as f64;
    // Falling by at least 20 MB a second, and not there yet.
    (slope < -20.0 * MB as f64 && last > CRITICAL as f64).then(|| (last - CRITICAL as f64) / -slope)
}

pub struct Recommendation {
    pub key: String,
    pub text: String,
    pub pid: Option<u32>,
    pub bytes: u64,
}

fn gb(b: u64) -> String {
    format!("{:.1} GB", b as f64 / GB as f64)
}

/// What the guard would ask for, biggest relief first.
pub fn recommend(procs: &[Process], roles: &BTreeMap<u32, Role>, foreground: Option<u32>, nori_running: bool) -> Vec<Recommendation> {
    let mut out = Vec::new();
    let mut by_size: Vec<&Process> = procs.iter().collect();
    by_size.sort_by(|a, b| b.private_bytes.cmp(&a.private_bytes));
    for p in &by_size {
        if roles.get(&p.pid) == Some(&Role::NoriOutside) && p.private_bytes >= STRAY {
            let tail = p.path.rsplit('\\').take(3).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\\");
            out.push(Recommendation {
                key: format!("stop:{}:{}", p.pid, p.created),
                text: format!(
                    "would ask the owner to stop {} ({}) holding {}: one of Nori's programs ({tail}) running without her app having started it",
                    p.name,
                    p.pid,
                    gb(p.private_bytes)
                ),
                pid: Some(p.pid),
                bytes: p.private_bytes,
            });
        }
    }
    for p in &by_size {
        if roles.get(&p.pid) == Some(&Role::Other) && p.private_bytes >= BIG && Some(p.pid) != foreground && !NEVER.contains(&bare(&p.name).as_str()) {
            out.push(Recommendation {
                key: format!("close:{}:{}", p.pid, p.created),
                text: format!("would ask the owner whether {} ({}), holding {} in the background, can be closed", p.name, p.pid, gb(p.private_bytes)),
                pid: Some(p.pid),
                bytes: p.private_bytes,
            });
        }
    }
    if nori_running {
        let hers: u64 = procs.iter().filter(|p| roles.get(&p.pid) == Some(&Role::Nori)).map(|p| p.private_bytes).sum();
        if let Some(model) = by_size.iter().find(|p| roles.get(&p.pid) == Some(&Role::Nori) && bare(&p.name) == "llama-server") {
            out.push(Recommendation {
                key: "nori-own".into(),
                text: format!(
                    "Nori's own processes hold {}, her biggest model server {} ({}); if nothing else can go, a smaller model would leave more room",
                    gb(hers),
                    gb(model.private_bytes),
                    model.pid
                ),
                pid: None,
                bytes: 0,
            });
        }
    } else {
        out.push(Recommendation { key: "nori-down".into(), text: "Nori is not running; her model needs this memory free to start".into(), pid: None, bytes: 0 });
    }
    out
}

pub struct Guard {
    history: VecDeque<(f64, u64)>,
    episode: Option<Episode>,
    calm_since: Option<f64>,
    last_scan: f64,
    scan: Value,
    log: Option<File>,
}

struct Episode {
    started: f64,
    lowest: u64,
    told: BTreeSet<String>,
}

impl Guard {
    pub fn new(data: &Path) -> Self {
        let log = std::fs::create_dir_all(data).ok().and_then(|_| OpenOptions::new().create(true).append(true).open(data.join("memory-guard.jsonl")).ok());
        Guard { history: VecDeque::new(), episode: None, calm_since: None, last_scan: -1000.0, scan: Value::Null, log }
    }

    fn record(&mut self, t: f64, event: &str, detail: Value) {
        if let Some(log) = self.log.as_mut() {
            let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let _ = writeln!(log, "{}", json!({ "unix": unix, "t": t, "event": event, "detail": detail }));
        }
    }

    /// One second. Returns the guard's state for the panel; `say` gets each new decision.
    pub fn tick(&mut self, t: f64, foreground: Option<u32>, mut say: impl FnMut(String)) -> Value {
        let Some(m) = crate::win::memory_status() else { return json!({ "error": "cannot read the PC's memory" }) };
        let free = m.available.min(m.commit_available);
        self.history.push_back((t, m.available));
        while self.history.len() > 30 {
            self.history.pop_front();
        }
        let ram_level = level(m.available);
        let commit_level = level(m.commit_available);
        let lvl = worse(ram_level, commit_level);
        let forecast = seconds_to_critical(&self.history);
        let worried = lvl != "ok" || forecast.is_some_and(|s| s < 60.0);

        // Programs every 5 s; at once when the PC first gets worried.
        if t - self.last_scan >= 5.0 || (worried && self.episode.is_none()) {
            self.last_scan = t;
            self.scan = self.scan_programs(t, foreground, &m, worried, lvl, forecast, &mut say);
        }
        if worried {
            self.calm_since = None;
            if let Some(e) = self.episode.as_mut() {
                e.lowest = e.lowest.min(free);
            }
        } else if let Some(e) = &self.episode {
            let since = *self.calm_since.get_or_insert(t);
            if t - since >= CALM_SECONDS {
                let (started, lowest) = (e.started, e.lowest);
                say(format!("memory is fine again ({} free); the low stretch lasted {:.0} s, lowest {}", gb(free), since - started, gb(lowest)));
                self.record(t, "calm", json!({ "lasted_s": since - started, "lowest_free_bytes": lowest }));
                self.episode = None;
            }
        }
        json!({
            "level": lvl,
            "ram": { "available_bytes": m.available, "total_bytes": m.total, "level": ram_level },
            "commit": { "available_bytes": m.commit_available, "total_bytes": m.commit_total, "level": commit_level },
            "seconds_to_critical": forecast,
            "watching_only": true,
            "programs": self.scan,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_programs(&mut self, t: f64, foreground: Option<u32>, m: &MemoryStatus, worried: bool, lvl: &str, forecast: Option<f64>, say: &mut impl FnMut(String)) -> Value {
        let procs = crate::win::processes();
        let roles = classify(&procs);
        let nori: Vec<&Process> = procs.iter().filter(|p| roles.get(&p.pid) == Some(&Role::Nori)).collect();
        let nori_running = nori.iter().any(|p| is_nori_app(p));
        let mut top: Vec<&Process> = procs.iter().collect();
        top.sort_by(|a, b| b.private_bytes.cmp(&a.private_bytes));
        let recs = recommend(&procs, &roles, foreground, nori_running);

        if worried {
            let free = m.available.min(m.commit_available);
            if self.episode.is_none() {
                let why = match forecast {
                    Some(s) if lvl == "ok" => format!("free memory is falling and will be critical in about {s:.0} s"),
                    _ => format!("memory is {lvl}: {} physical and {} commit free", gb(m.available), gb(m.commit_available)),
                };
                say(why.clone());
                self.record(t, "low", json!({ "why": why, "available_bytes": m.available, "commit_available_bytes": m.commit_available }));
                self.episode = Some(Episode { started: t, lowest: free, told: BTreeSet::new() });
            }
            let mut new = Vec::new();
            if let Some(e) = self.episode.as_mut() {
                for r in &recs {
                    if e.told.insert(r.key.clone()) {
                        new.push((r.text.clone(), r.pid, r.bytes));
                    }
                }
            }
            for (text, pid, bytes) in new {
                say(text.clone());
                self.record(t, "would", json!({ "what": text, "pid": pid, "bytes": bytes }));
            }
        }
        let item = |p: &Process| json!({ "pid": p.pid, "name": p.name, "private_bytes": p.private_bytes, "role": roles.get(&p.pid).map_or("other", |r| r.name()) });
        json!({
            "nori_running": nori_running,
            "nori_processes": nori.len(),
            "nori_private_bytes": nori.iter().map(|p| p.private_bytes).sum::<u64>(),
            "outside_her_app": procs.iter().filter(|p| roles.get(&p.pid) == Some(&Role::NoriOutside) && p.private_bytes >= 64 * MB).map(item).collect::<Vec<_>>(),
            "biggest": top.iter().take(6).map(|p| item(p)).collect::<Vec<_>>(),
            "recommendations": recs.iter().map(|r| r.text.clone()).collect::<Vec<_>>(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, parent: u32, name: &str, path: &str, gbs: f64, created: u64) -> Process {
        Process { pid, parent, name: name.into(), path: path.into(), private_bytes: (gbs * GB as f64) as u64, working_set: 0, created }
    }

    fn pc() -> Vec<Process> {
        vec![
            p(10, 1, "Nori.exe", r"C:\Program Files\Nori\Nori.exe", 0.4, 100),
            p(11, 10, "Nori.exe", r"C:\Program Files\Nori\Nori.exe", 0.3, 110),
            p(12, 10, "llama-server.exe", r"C:\Program Files\Nori\resources\NoriSuite\runtime\llama-server.exe", 9.0, 120),
            p(13, 10, "python.exe", r"C:\Program Files\Nori\resources\NoriSuite\integrations\image-generation\runtime\ComfyUI_windows_portable\python_embeded\python.exe", 3.0, 130),
            // Her image runtime from the source folder, its starter gone.
            p(20, 99, "python.exe", r"C:\Nori\integrations\image-generation\runtime\ComfyUI_windows_portable\python_embeded\python.exe", 14.0, 200),
            // Same number reuse: parent 30 started after its "child".
            p(31, 30, "python.exe", r"C:\Users\Studio\AppData\Local\Programs\Python\Python311\python.exe", 2.0, 300),
            p(30, 10, "Nori.exe", r"C:\Program Files\Nori\Nori.exe", 0.1, 400),
            p(40, 1, "Unity.exe", r"C:\Program Files\Unity\Unity.exe", 4.0, 500),
            p(41, 1, "obs64.exe", r"C:\Program Files\obs-studio\bin\64bit\obs64.exe", 2.0, 510),
            p(42, 1, "game.exe", r"D:\Games\game.exe", 6.0, 520),
        ]
    }

    #[test]
    fn roles() {
        let r = classify(&pc());
        assert_eq!(r[&10], Role::Nori);
        assert_eq!(r[&12], Role::Nori);
        assert_eq!(r[&13], Role::Nori);
        assert_eq!(r[&20], Role::NoriOutside);
        assert_eq!(r[&31], Role::Other, "a reused parent number does not make it hers");
        assert_eq!(r[&40], Role::Other);
    }

    #[test]
    fn recommendations_put_her_stray_runtime_first_and_spare_her_and_the_stream() {
        let procs = pc();
        let r = classify(&procs);
        let recs = recommend(&procs, &r, Some(42), true);
        assert!(recs[0].text.contains("stop python.exe (20)"), "{}", recs[0].text);
        assert!(recs.iter().any(|x| x.text.contains("Unity.exe (40)")));
        assert!(!recs.iter().any(|x| x.text.contains("obs64")), "never the stream");
        assert!(!recs.iter().any(|x| x.text.contains("game.exe")), "never the program in front");
        assert!(!recs.iter().any(|x| x.pid == Some(12) || x.pid == Some(13)), "never her own processes");
        assert!(recs.iter().any(|x| x.key == "nori-own"));
    }

    #[test]
    fn levels_and_forecast() {
        assert_eq!(level(8 * GB), "ok");
        assert_eq!(level(3 * GB), "tight");
        assert_eq!(level(GB), "critical");
        let falling: VecDeque<(f64, u64)> = (0..10).map(|i| (i as f64, 6 * GB - i as u64 * 100 * MB)).collect();
        let s = seconds_to_critical(&falling).unwrap();
        // 5.1 GB left at the last sample, 1.5 GB is critical, 100 MB/s.
        assert!((s - 36.9).abs() < 1.0, "{s}");
        let steady: VecDeque<(f64, u64)> = (0..10).map(|i| (i as f64, 6 * GB + (i % 2) as u64 * MB)).collect();
        assert!(seconds_to_critical(&steady).is_none());
    }
}
