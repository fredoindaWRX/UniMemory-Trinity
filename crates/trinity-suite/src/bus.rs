//! How the three layers talk: every message goes through here, so the
//! traffic between them is counted and can be shown.

use std::collections::{BTreeMap, VecDeque};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{json, Value};
pub use trinity_protocol::Layer;

pub struct Message {
    pub from: Layer,
    pub topic: &'static str,
    pub body: Value,
}

pub fn name(layer: Layer) -> &'static str {
    match layer {
        Layer::Genesis => "genesis",
        Layer::Foundation => "foundation",
        Layer::Intelligence => "intelligence",
    }
}

fn index(layer: Layer) -> usize {
    match layer {
        Layer::Genesis => 0,
        Layer::Foundation => 1,
        Layer::Intelligence => 2,
    }
}

/// What the suite knows right now: one section per layer, written by that
/// layer only, plus the traffic between them and what was decided.
#[derive(Default)]
struct Model {
    layers: [Value; 3],
    traffic: BTreeMap<String, u64>,
    recent: VecDeque<Value>,
    decisions: VecDeque<Value>,
}

#[derive(Clone)]
pub struct Bus {
    to: [Sender<Message>; 3],
    model: Arc<Mutex<Model>>,
    started: Instant,
    mode: &'static str,
}

impl Bus {
    pub fn new(mode: &'static str) -> (Bus, [Receiver<Message>; 3]) {
        let (g, gr) = channel();
        let (f, fr) = channel();
        let (i, ir) = channel();
        (Bus { to: [g, f, i], model: Arc::default(), started: Instant::now(), mode }, [gr, fr, ir])
    }

    pub fn seconds(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn send(&self, from: Layer, to: Layer, topic: &'static str, body: Value) {
        {
            let mut model = self.model.lock().unwrap_or_else(|e| e.into_inner());
            *model.traffic.entry(format!("{}>{}", name(from), name(to))).or_default() += 1;
            // The every-second feed would push everything else out of the list.
            if topic != "pressure" {
                model.recent.push_front(json!({ "t": self.seconds(), "from": name(from), "to": name(to), "topic": topic }));
                model.recent.truncate(40);
            }
        }
        let _ = self.to[index(to)].send(Message { from, topic, body });
    }

    /// A layer's own section of the shared model.
    pub fn publish(&self, layer: Layer, state: Value) {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).layers[index(layer)] = state;
    }

    pub fn section(&self, layer: Layer) -> Value {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).layers[index(layer)].clone()
    }

    pub fn decided(&self, layer: Layer, what: String) {
        eprintln!("[{:8.1}s] {}: {what}", self.seconds(), name(layer));
        let mut model = self.model.lock().unwrap_or_else(|e| e.into_inner());
        model.decisions.push_front(json!({ "t": self.seconds(), "layer": name(layer), "what": what }));
        model.decisions.truncate(60);
    }

    pub fn snapshot(&self) -> Value {
        let model = self.model.lock().unwrap_or_else(|e| e.into_inner());
        json!({
            "suite": "VICE UniMemory Trinity",
            "protocol": trinity_protocol::PROTOCOL_VERSION,
            "mode": self.mode,
            "uptime_s": self.seconds(),
            "genesis": model.layers[0],
            "foundation": model.layers[1],
            "intelligence": model.layers[2],
            "traffic": model.traffic,
            "recent": model.recent,
            "decisions": model.decisions,
        })
    }
}
