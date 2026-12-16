//! Foundation: the layer attached to the operating system. Every second it
//! reads what Windows reports (the cards' memory per program, processor
//! use, memory pressure), measures that against the limits Genesis gave,
//! tells Intelligence how tight things are, and decides: which loans are
//! admitted, and which background programs are held back while a program
//! with a deadline is short of something.
//!
//! In `shadow` it decides and logs only. In `on` it acts, through documented
//! Windows calls that are undone when the pressure ends or the suite stops.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use trinity_protocol::proof::{Loan, LoanBook, Platform, RecoveryPath, Resource, Step, StepKind, Tier};
use trinity_protocol::ResourceKind;

use crate::bus::{Bus, Layer, Message};
use crate::{memguard, pdh, win};

fn level(used: f64) -> &'static str {
    if used >= 0.92 {
        "critical"
    } else if used >= 0.80 {
        "tight"
    } else {
        "ok"
    }
}

struct Adapter {
    name: String,
    total: u64,
    integrated: bool,
    used: u64,
    peak: u64,
    /// Seconds until full at the present rate, from Intelligence.
    forecast_s: Option<f64>,
}

struct Foundation {
    bus: Bus,
    act: bool,
    /// False in mode `off`: observe and report only.
    decide: bool,
    adapters: BTreeMap<String, Adapter>,
    ram_total: u64,
    ram_min: u64,
    cpu_peak: f64,
    intent: Value,
    /// Programs held back (or, in shadow, that would be): pid -> name, what to undo.
    held: BTreeMap<u32, (String, Option<win::Held>)>,
    calm: u32,
    book: Option<LoanBook>,
    /// (client, the client's id) -> the book's id.
    loans: BTreeMap<(u64, u64), u64>,
    next_loan: u64,
    asked_reprobe: f64,
    /// Watches for the PC running out of memory; recommends only.
    guard: memguard::Guard,
}

impl Foundation {
    fn capabilities(&mut self, caps: &Value) {
        self.ram_total = caps["memory"]["total_bytes"].as_u64().unwrap_or(0);
        self.adapters.clear();
        for a in caps["adapters"].as_array().into_iter().flatten() {
            self.adapters.insert(
                a["luid"].as_str().unwrap_or_default().to_owned(),
                Adapter {
                    name: a["name"].as_str().unwrap_or_default().to_owned(),
                    total: a["dedicated_bytes"].as_u64().unwrap_or(0),
                    integrated: a["integrated"].as_bool().unwrap_or(false),
                    used: 0,
                    peak: 0,
                    forecast_s: None,
                },
            );
        }
        // Recoveries queue on each card's link: one resource per card.
        let platform = Platform {
            resources: self.adapters.keys().map(|luid| Resource { name: format!("link:{luid}"), kind: ResourceKind::LinkBandwidth, capacity_bytes: None }).collect(),
            safety_ms: 1.0,
        };
        self.book = Some(LoanBook::new(platform, Tier::SimultaneousRecall));
        self.loans.clear();
        self.bus.decided(Layer::Foundation, format!("limits from Genesis: {} cards, {} MB of memory", self.adapters.len(), self.ram_total >> 20));
    }

    fn offer(&mut self, body: &Value) {
        let (client, id) = (body["client"].as_u64().unwrap_or(0), body["id"].as_u64().unwrap_or(0));
        let (deadline_ms, bound_ms) = (body["deadline_ms"].as_f64().unwrap_or(0.0), body["bound_ms"].as_f64().unwrap_or(f64::INFINITY));
        let mut answer = json!({ "client": client, "id": id, "granted": false });
        if !self.decide {
            answer["refused"] = json!("the suite is in mode off");
        } else if let Some(book) = self.book.as_mut() {
            // The card named, else the one with the most memory.
            let named = body["adapter"].as_str().and_then(|luid| book.platform.id(&format!("link:{luid}")));
            let biggest = self.adapters.iter().max_by_key(|(_, a)| a.total).and_then(|(luid, _)| book.platform.id(&format!("link:{luid}")));
            match named.or(biggest) {
                Some(resource) if bound_ms.is_finite() => {
                    let book_id = self.next_loan;
                    let path = RecoveryPath { steps: vec![Step { resource, kind: StepKind::Transfer, bound_ms }], backing: vec![] };
                    match book.admit(Loan { id: book_id, version: 1, deadline_ms, paths: vec![path] }) {
                        Ok(tier) => {
                            self.next_loan += 1;
                            self.loans.insert((client, id), book_id);
                            answer["granted"] = json!(true);
                            answer["tier"] = json!(tier);
                        }
                        Err(refusal) => answer["refused"] = json!(refusal),
                    }
                }
                _ => answer["refused"] = json!("no card or no bound"),
            }
            answer["outstanding"] = json!(book.loans().len());
        }
        self.bus.decided(
            Layer::Foundation,
            format!("loan {id} of client {client} ({bound_ms:.0} ms to restore, {deadline_ms:.0} ms allowed): {}", if answer["granted"] == true { "admitted" } else { "refused" }),
        );
        self.bus.send(Layer::Foundation, Layer::Intelligence, "loan", answer);
    }

    /// A client wants everything it lent back: the order its recoveries
    /// were certified in, and those loans are closed.
    fn recall(&mut self, client: u64) {
        let Some(book) = self.book.as_mut() else { return };
        let mine: BTreeMap<u64, u64> = self.loans.iter().filter(|((c, _), _)| *c == client).map(|((_, id), book_id)| (*book_id, *id)).collect();
        let mut order: Vec<(f64, u64)> =
            book.certificate().entries.iter().filter_map(|e| mine.get(&e.loan).map(|id| (e.starts.first().copied().unwrap_or(0.0), *id))).collect();
        order.sort_by(|a, b| a.0.total_cmp(&b.0));
        for book_id in mine.keys() {
            book.settle(*book_id);
        }
        self.loans.retain(|(c, _), _| *c != client);
        self.bus.send(Layer::Foundation, Layer::Intelligence, "return_order", json!({ "client": client, "ids": order.iter().map(|o| o.1).collect::<Vec<_>>() }));
    }

    fn release_all(&mut self, why: &str) {
        if self.held.is_empty() {
            return;
        }
        let names: Vec<String> = self.held.values().map(|h| h.0.clone()).collect();
        for (pid, (_, held)) in std::mem::take(&mut self.held) {
            if let Some(held) = held {
                win::release(pid, &held);
            }
        }
        self.bus.decided(Layer::Foundation, format!("{} {}: {why}", if self.act { "released" } else { "would release" }, names.join(", ")));
    }

    fn tick(&mut self, observer: &mut pdh::Observer, cpu: &mut win::CpuMeter, started: Instant, ticks: u64) {
        let sample = observer.sample(started.elapsed().as_millis() as u64, 24);
        let cpu_percent = cpu.percent();
        self.cpu_peak = self.cpu_peak.max(cpu_percent);
        self.ram_min = self.ram_min.min(sample.available_ram_bytes);
        for a in self.adapters.values_mut() {
            a.used = 0;
        }
        let listed = !self.adapters.is_empty();
        for seen in &sample.adapters {
            match self.adapters.get_mut(&seen.luid) {
                Some(a) => {
                    a.used = seen.dedicated_bytes;
                    a.peak = a.peak.max(seen.dedicated_bytes);
                }
                // A card Genesis did not list: the firmware view is out of date.
                None if seen.dedicated_bytes > (64 << 20) && listed && self.bus.seconds() - self.asked_reprobe > 60.0 => {
                    self.asked_reprobe = self.bus.seconds();
                    self.bus.send(Layer::Foundation, Layer::Genesis, "reprobe", json!({ "why": format!("card {} is in use but not in the manifest", seen.luid) }));
                }
                None => {}
            }
        }
        let ram_used = if self.ram_total > 0 { 1.0 - sample.available_ram_bytes as f64 / self.ram_total as f64 } else { 0.0 };
        let ram_level = if sample.low_memory == Some(true) { "critical" } else { level((ram_used - 0.10).max(0.0)) };
        let card = |a: &Adapter| {
            let used = if a.total > 0 { a.used as f64 / a.total as f64 } else { 0.0 };
            // About to fill counts as tight before it is.
            let soon = a.forecast_s.is_some_and(|s| s < 30.0);
            if a.integrated {
                "ok"
            } else if soon && level(used) == "ok" {
                "tight"
            } else {
                level(used)
            }
        };
        let adapters: Vec<Value> = self
            .adapters
            .iter()
            .map(|(luid, a)| json!({ "luid": luid, "name": a.name, "used_bytes": a.used, "total_bytes": a.total, "level": card(a), "forecast_s": a.forecast_s, "integrated": a.integrated }))
            .collect();

        // Who is short of what, and who is held back for it.
        let deadline = &self.intent["deadline"];
        let deadline_pid = deadline["pid"].as_u64().map(|p| p as u32);
        let deadline_card = deadline["luid"].as_str().and_then(|l| self.adapters.get(l)).map_or("ok", card);
        let mut short: Vec<String> = Vec::new();
        if deadline_card != "ok" {
            short.push(format!("its card's memory is {deadline_card}"));
        }
        if cpu_percent >= 85.0 {
            short.push(format!("the processor is at {cpu_percent:.0}%"));
        }
        if ram_level != "ok" {
            short.push(format!("the PC's memory is {ram_level}"));
        }
        let wanted: BTreeMap<u32, String> = if self.decide && deadline_pid.is_some() && !short.is_empty() {
            self.intent["background"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|b| Some((b["pid"].as_u64()? as u32, b["name"].as_str()?.to_owned())))
                .filter(|(pid, _)| Some(*pid) != deadline_pid)
                .collect()
        } else {
            BTreeMap::new()
        };
        if wanted.is_empty() {
            self.calm += 1;
            if self.calm >= 10 {
                self.release_all("nothing is short any more");
            }
        } else {
            self.calm = 0;
            for (pid, name) in &wanted {
                if self.held.contains_key(pid) {
                    continue;
                }
                let held = if self.act { win::hold_back(*pid) } else { None };
                let done = match (self.act, held.is_some()) {
                    (false, _) => "would hold back",
                    (true, true) => "held back",
                    (true, false) => "could not hold back",
                };
                self.bus.decided(
                    Layer::Foundation,
                    format!("{done} {name} ({pid}) for {}: {}", deadline["name"].as_str().unwrap_or("the foreground program"), short.join(", ")),
                );
                self.held.insert(*pid, (name.clone(), held));
            }
            // A program that became the foreground one, or left, is let go.
            let gone: Vec<u32> = self.held.keys().filter(|pid| !wanted.contains_key(pid)).copied().collect();
            for pid in gone {
                if let Some((name, held)) = self.held.remove(&pid) {
                    if let Some(held) = held {
                        win::release(pid, &held);
                    }
                    self.bus.decided(Layer::Foundation, format!("{} {name} ({pid}): no longer in the background", if self.act { "released" } else { "would release" }));
                }
            }
        }

        let pressure = json!({
            "cpu_percent": cpu_percent,
            "ram": { "available_bytes": sample.available_ram_bytes, "total_bytes": self.ram_total, "level": ram_level },
            "adapters": adapters,
            "processes": sample.processes,
            "short": short,
        });
        let bus = &self.bus;
        let guard = self.guard.tick(bus.seconds(), win::foreground_pid(), |what| bus.decided(Layer::Foundation, format!("memory guard: {what}")));
        let wall_ms = started.elapsed().as_secs_f64() * 1000.0;
        self.bus.publish(
            Layer::Foundation,
            json!({
                "acting": self.act,
                "samples": ticks,
                "pressure": pressure,
                "held_back": self.held.iter().map(|(pid, (name, held))| json!({ "pid": pid, "name": name, "applied": held.is_some() })).collect::<Vec<_>>(),
                "loans_outstanding": self.book.as_ref().map_or(0, |b| b.loans().len()),
                "memory_guard": guard,
                "suite_core_percent": 100.0 * pdh::own_cpu_ms() / wall_ms.max(1.0),
            }),
        );
        self.bus.send(Layer::Foundation, Layer::Intelligence, "pressure", pressure);
        // What was really seen, for Genesis to keep beside what the firmware claims.
        if ticks % 30 == 0 {
            let peaks: BTreeMap<&String, u64> = self.adapters.iter().map(|(luid, a)| (luid, a.peak)).collect();
            self.bus.send(
                Layer::Foundation,
                Layer::Genesis,
                "validation",
                json!({ "adapter_peak_bytes": peaks, "ram_min_available_bytes": self.ram_min, "cpu_peak_percent": self.cpu_peak }),
            );
        }
    }
}

pub fn run(bus: Bus, rx: Receiver<Message>, mode: &str, data: &std::path::Path, stop: Arc<AtomicBool>) {
    let mut observer = match pdh::Observer::open() {
        Ok(o) => o,
        Err(e) => {
            bus.publish(Layer::Foundation, json!({ "error": format!("cannot read Windows performance counters: {e}") }));
            return;
        }
    };
    // Use is a rate, so the first collection only primes it.
    observer.collect();
    let mut cpu = win::CpuMeter::default();
    cpu.percent();
    let mut f = Foundation {
        bus,
        act: mode == "on",
        decide: mode != "off",
        adapters: BTreeMap::new(),
        ram_total: 0,
        ram_min: u64::MAX,
        cpu_peak: 0.0,
        intent: Value::Null,
        held: BTreeMap::new(),
        calm: 0,
        book: None,
        loans: BTreeMap::new(),
        next_loan: 1,
        asked_reprobe: -1000.0,
        guard: memguard::Guard::new(data),
    };
    let started = Instant::now();
    let mut ticks = 0u64;
    let mut next = started + Duration::from_secs(1);
    while !stop.load(Ordering::Relaxed) {
        match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(message) => match (message.from, message.topic) {
                (Layer::Genesis, "capabilities") => f.capabilities(&message.body),
                (Layer::Intelligence, "intent") => f.intent = message.body,
                (Layer::Intelligence, "forecast") => {
                    if let Some(a) = message.body["luid"].as_str().and_then(|l| f.adapters.get_mut(l)) {
                        a.forecast_s = message.body["seconds_to_full"].as_f64();
                    }
                }
                (Layer::Intelligence, "offer") => f.offer(&message.body),
                (Layer::Intelligence, "recall") => f.recall(message.body["client"].as_u64().unwrap_or(0)),
                (Layer::Intelligence, "settle") => {
                    let key = (message.body["client"].as_u64().unwrap_or(0), message.body["id"].as_u64().unwrap_or(0));
                    if let (Some(book_id), Some(book)) = (f.loans.remove(&key), f.book.as_mut()) {
                        book.settle(book_id);
                    }
                }
                _ => {}
            },
            Err(_) => {
                ticks += 1;
                next += Duration::from_secs(1);
                f.tick(&mut observer, &mut cpu, started, ticks);
            }
        }
    }
    f.release_all("the suite is stopping");
}
