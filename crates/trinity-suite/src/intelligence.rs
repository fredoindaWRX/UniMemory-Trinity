//! Intelligence: the layer attached to the running programs. It works out
//! which program the person is using and which are in the background, learns
//! what each program needs on this machine, forecasts when a card will fill,
//! and speaks for programs that connect to the suite themselves: their
//! deadlines, the memory they offer to lend, their recalls.
//!
//! It tells Foundation the intent and the forecasts, and gives Genesis what
//! it learned to keep under the machine's identity.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::bus::{Bus, Layer, Message};
use crate::win;

/// Programs never named as background: the system's own, the stream, Nori
/// and her models, and this suite.
const PROTECTED: [&str; 16] = [
    "system", "registry", "csrss", "dwm", "explorer", "winlogon", "lsass", "services", "svchost", "audiodg", "obs64", "nori", "llama-server", "trinity",
    "searchhost", "shellexperiencehost",
];

fn protected(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let name = name.trim_end_matches(".exe");
    name.is_empty() || PROTECTED.contains(&name)
}

/// What a connected program said, or that it left.
enum FromApp {
    Line(u64, Value),
    Gone(u64),
}

struct Client {
    name: String,
    pid: Option<u32>,
    deadline_ms: Option<f64>,
    phase: String,
    out: TcpStream,
}

#[derive(Default)]
struct Learned {
    peak_bytes: u64,
    peak_util: f64,
    seconds: u64,
}

struct Intelligence {
    bus: Bus,
    known: Map<String, Value>,
    learned: BTreeMap<String, Learned>,
    /// Programs seen this run, so a start is announced once.
    seen: BTreeMap<u32, String>,
    history: BTreeMap<String, VecDeque<u64>>,
    forecast: BTreeMap<String, Option<f64>>,
    intent: Value,
    clients: BTreeMap<u64, Client>,
    ticks: u64,
}

impl Intelligence {
    fn tell(&mut self, client: u64, line: Value) {
        if let Some(c) = self.clients.get_mut(&client) {
            let _ = writeln!(c.out, "{line}");
        }
    }

    fn pressure(&mut self, body: &Value) {
        self.ticks += 1;
        let foreground = win::foreground_pid();
        let mut deadline = Value::Null;
        let mut background: Vec<Value> = Vec::new();
        let mut programs: Vec<Value> = Vec::new();
        // A program that told the suite its deadline is the one with a
        // deadline; else the one in front, if it is using a card.
        let declared: Option<u32> = self.clients.values().filter(|c| c.deadline_ms.is_some()).find_map(|c| c.pid);
        for p in body["processes"].as_array().into_iter().flatten() {
            let (Some(pid), Some(name)) = (p["pid"].as_u64().map(|p| p as u32), p["name"].as_str()) else { continue };
            let (bytes, util) = (p["dedicated_bytes"].as_u64().unwrap_or(0), p["gpu_util_percent"].as_f64().unwrap_or(0.0));
            let key = name.to_ascii_lowercase();
            let l = self.learned.entry(key.clone()).or_default();
            l.peak_bytes = l.peak_bytes.max(bytes);
            l.peak_util = l.peak_util.max(util);
            l.seconds += 1;
            if !protected(name) && self.seen.insert(pid, key.clone()).is_none() && self.ticks > 3 {
                // What Genesis kept about this program from earlier runs.
                if let Some(peak) = self.known.get(&key).and_then(|k| k["peak_bytes"].as_u64()).filter(|b| *b > (256 << 20)) {
                    self.bus.decided(Layer::Intelligence, format!("{name} ({pid}) started; on this machine it has used up to {} MB of card memory", peak >> 20));
                    self.bus.send(Layer::Intelligence, Layer::Foundation, "expect", json!({ "pid": pid, "name": name, "luid": p["luid"], "peak_bytes": peak }));
                }
            }
            let front = declared.map_or(foreground == Some(pid), |d| d == pid);
            let role = if front {
                "foreground"
            } else if protected(name) {
                "protected"
            } else {
                "background"
            };
            if front && deadline.is_null() {
                deadline = json!({ "pid": pid, "name": name, "luid": p["luid"] });
            } else if role == "background" && (bytes > (128 << 20) || util > 5.0) {
                background.push(json!({ "pid": pid, "name": name }));
            }
            programs.push(json!({ "pid": pid, "name": name, "role": role, "card_bytes": bytes, "card_use_percent": util }));
        }
        let intent = json!({ "deadline": deadline, "background": background });
        if intent != self.intent {
            self.intent = intent.clone();
            self.bus.send(Layer::Intelligence, Layer::Foundation, "intent", intent);
        }

        // When does each card fill at the rate of the last ten seconds?
        for a in body["adapters"].as_array().into_iter().flatten() {
            let (Some(luid), Some(used), Some(total)) = (a["luid"].as_str(), a["used_bytes"].as_u64(), a["total_bytes"].as_u64()) else { continue };
            let h = self.history.entry(luid.to_owned()).or_default();
            h.push_back(used);
            if h.len() > 10 {
                h.pop_front();
            }
            let rate = (used as f64 - *h.front().unwrap_or(&used) as f64) / (h.len().max(2) - 1) as f64;
            let seconds = (h.len() == 10 && rate > (16 << 20) as f64 && total > used).then(|| (total - used) as f64 / rate).filter(|s| *s < 120.0);
            let last = self.forecast.insert(luid.to_owned(), seconds).flatten();
            if seconds.is_some() != last.is_some() || seconds.zip(last).is_some_and(|(now, then)| (now - then).abs() > 5.0) {
                if let (Some(s), None) = (seconds, last) {
                    self.bus.decided(Layer::Intelligence, format!("{} fills in about {s:.0} s at this rate", a["name"].as_str().unwrap_or(luid)));
                }
                self.bus.send(Layer::Intelligence, Layer::Foundation, "forecast", json!({ "luid": luid, "seconds_to_full": seconds }));
            }
        }

        // Connected programs hear when what they depend on changes level.
        let short = body["short"].as_array().map_or(0, Vec::len);
        if self.ticks % 5 == 0 || short > 0 {
            let line = json!({ "pressure": { "ram": body["ram"]["level"], "adapters": body["adapters"], "short": body["short"] } });
            for id in self.clients.keys().copied().collect::<Vec<_>>() {
                self.tell(id, line.clone());
            }
        }
        if self.ticks % 60 == 0 {
            self.store();
        }
        self.bus.publish(
            Layer::Intelligence,
            json!({
                "foreground": deadline,
                "programs": programs,
                "background": background,
                "forecast": self.forecast,
                "known_programs": self.known.len(),
                "learned_this_run": self.learned.len(),
                "connected": self.clients.iter().map(|(id, c)| json!({ "client": id, "name": c.name, "pid": c.pid, "deadline_ms": c.deadline_ms, "phase": c.phase })).collect::<Vec<_>>(),
            }),
        );
    }

    /// Hands Genesis what was learned, never lowering what it already knew.
    fn store(&mut self) {
        let mut out = Map::new();
        for (name, l) in &self.learned {
            if protected(name) || l.peak_bytes < (64 << 20) {
                continue;
            }
            let before = self.known.get(name);
            let peak = l.peak_bytes.max(before.and_then(|b| b["peak_bytes"].as_u64()).unwrap_or(0));
            let util = l.peak_util.max(before.and_then(|b| b["peak_util_percent"].as_f64()).unwrap_or(0.0));
            let entry = json!({ "peak_bytes": peak, "peak_util_percent": util, "seen_seconds": l.seconds + before.and_then(|b| b["seen_seconds"].as_u64()).unwrap_or(0) });
            out.insert(name.clone(), entry);
        }
        if !out.is_empty() {
            self.bus.send(Layer::Intelligence, Layer::Genesis, "profile_store", Value::Object(out));
        }
    }

    fn from_app(&mut self, id: u64, v: &Value) {
        if let Some(hello) = v.get("hello") {
            if let Some(c) = self.clients.get_mut(&id) {
                c.name = hello["name"].as_str().unwrap_or("program").to_owned();
                c.pid = hello["pid"].as_u64().map(|p| p as u32);
                c.deadline_ms = hello["deadline_ms"].as_f64();
                let (name, deadline) = (c.name.clone(), c.deadline_ms);
                self.bus.decided(Layer::Intelligence, format!("{name} connected{}", deadline.map_or(String::new(), |d| format!(", deadline {d:.0} ms"))));
            }
            let caps = self.bus.section(Layer::Genesis)["capabilities"].clone();
            self.tell(id, json!({ "welcome": { "client": id, "mode": self.bus.snapshot()["mode"], "adapters": caps["adapters"], "cpu": caps["cpu"] } }));
        } else if let Some(offer) = v.get("offer") {
            let mut body = offer.clone();
            body["client"] = json!(id);
            self.bus.send(Layer::Intelligence, Layer::Foundation, "offer", body);
        } else if v.get("recall").is_some() {
            self.bus.send(Layer::Intelligence, Layer::Foundation, "recall", json!({ "client": id }));
        } else if let Some(settled) = v.get("settle") {
            self.bus.send(Layer::Intelligence, Layer::Foundation, "settle", json!({ "client": id, "id": settled }));
        } else if let Some(phase) = v["phase"].as_str() {
            if let Some(c) = self.clients.get_mut(&id) {
                c.phase = phase.to_owned();
            }
        }
    }
}

fn serve(listener: TcpListener, to: Sender<(u64, Option<TcpStream>, FromApp)>) {
    for (id, stream) in (1u64..).zip(listener.incoming()) {
        let Ok(stream) = stream else { continue };
        let Ok(out) = stream.try_clone() else { continue };
        if to.send((id, Some(out), FromApp::Line(id, Value::Null))).is_err() {
            return;
        }
        let to = to.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if to.send((id, None, FromApp::Line(id, v))).is_err() {
                        return;
                    }
                }
            }
            let _ = to.send((id, None, FromApp::Gone(id)));
        });
    }
}

pub fn run(bus: Bus, rx: Receiver<Message>, port: u16, stop: Arc<AtomicBool>) {
    let (to, apps) = channel();
    // This PC only.
    match TcpListener::bind(("127.0.0.1", port)) {
        Ok(listener) => {
            std::thread::spawn(move || serve(listener, to));
        }
        Err(e) => bus.decided(Layer::Intelligence, format!("programs cannot connect: port {port}: {e}")),
    }
    let mut i = Intelligence {
        bus,
        known: Map::new(),
        learned: BTreeMap::new(),
        seen: BTreeMap::new(),
        history: BTreeMap::new(),
        forecast: BTreeMap::new(),
        intent: Value::Null,
        clients: BTreeMap::new(),
        ticks: 0,
    };
    while !stop.load(Ordering::Relaxed) {
        if let Ok(message) = rx.recv_timeout(Duration::from_millis(50)) {
            match (message.from, message.topic) {
                (Layer::Genesis, "profile") => {
                    i.known = message.body["programs"].as_object().cloned().unwrap_or_default();
                }
                (Layer::Foundation, "pressure") => i.pressure(&message.body),
                (Layer::Foundation, "loan") => {
                    let client = message.body["client"].as_u64().unwrap_or(0);
                    i.tell(client, json!({ "loan": message.body }));
                }
                (Layer::Foundation, "return_order") => {
                    let client = message.body["client"].as_u64().unwrap_or(0);
                    i.tell(client, json!({ "return_order": message.body["ids"] }));
                }
                _ => {}
            }
        }
        while let Ok((id, out, event)) = apps.try_recv() {
            match (out, event) {
                (Some(out), _) => {
                    i.clients.insert(id, Client { name: "program".into(), pid: None, deadline_ms: None, phase: String::new(), out });
                }
                (None, FromApp::Line(id, v)) => i.from_app(id, &v),
                (None, FromApp::Gone(id)) => {
                    if let Some(c) = i.clients.remove(&id) {
                        i.bus.decided(Layer::Intelligence, format!("{} disconnected; its loans are recalled", c.name));
                        i.bus.send(Layer::Intelligence, Layer::Foundation, "recall", json!({ "client": id }));
                    }
                }
            }
        }
    }
    i.store();
}
