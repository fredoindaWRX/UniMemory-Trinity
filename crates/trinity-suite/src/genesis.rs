//! Genesis: the layer attached to the firmware. It reads what the BIOS/UEFI
//! publishes (ACPI and SMBIOS tables, the firmware's own settings), turns
//! that into the hardware's capabilities and limits for the other two
//! layers, and keeps what they learn under this machine's identity, so a
//! changed BIOS or part starts a new profile.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Map, Value};
use trinity_protocol::topology::TopologyManifest;

use crate::bus::{Bus, Layer, Message};
use crate::probe;

fn identity(m: &TopologyManifest) -> String {
    let mut text = format!(
        "{:?}|{:?}|{:?}|{}|{}",
        m.firmware.board_product, m.firmware.bios_version, m.firmware.bios_date, m.cpu.logical_processors, m.memory.total_physical_bytes
    );
    for gpu in &m.gpus {
        text += &format!("|{}:{}", gpu.name, gpu.dedicated_video_bytes);
    }
    // FNV-1a: an identity to file things under, not a secret.
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("{hash:016x}")
}

fn capabilities(m: &TopologyManifest, id: &str) -> Value {
    let l3 = m.cpu.caches.iter().filter(|c| c.level == 3).map(|c| u64::from(c.size_bytes)).max().unwrap_or(0);
    let adapters: Vec<Value> = m
        .gpus
        .iter()
        .filter(|g| !g.software)
        .map(|g| {
            json!({
                "luid": g.luid, "name": g.name,
                "dedicated_bytes": g.dedicated_video_bytes, "shared_bytes": g.shared_system_bytes,
                "budget_bytes": g.local_budget_bytes,
                // The memory an integrated card calls its own is the PC's.
                "integrated": g.dedicated_video_bytes < (1 << 30),
            })
        })
        .collect();
    json!({
        "identity": id,
        "firmware": {
            "kind": m.firmware.kind, "secure_boot": m.firmware.secure_boot,
            "bios_vendor": m.firmware.bios_vendor, "bios_version": m.firmware.bios_version, "bios_date": m.firmware.bios_date,
            "board": m.firmware.board_product,
        },
        "cpu": {
            "logical": m.cpu.logical_processors, "cores": m.cpu.cores.len(), "numa_nodes": m.cpu.numa_nodes, "l3_bytes": l3,
            "efficiency_classes": m.cpu.cores.iter().map(|c| c.efficiency_class).collect::<BTreeSet<_>>().len(),
        },
        "memory": {
            "total_bytes": m.memory.total_physical_bytes, "modules": m.memory.modules.len(),
            "speed_mts": m.memory.modules.iter().map(|x| x.configured_speed_mts).max(),
        },
        "adapters": adapters,
        "acpi_tables": m.acpi_tables.len(),
        "gaps": m.gaps,
    })
}

struct Genesis {
    bus: Bus,
    data: PathBuf,
    probes: u64,
    id: String,
    profile: Map<String, Value>,
    caps: Value,
    reason: String,
}

impl Genesis {
    fn publish(&self) {
        self.bus.publish(
            Layer::Genesis,
            json!({ "capabilities": self.caps, "probes": self.probes, "last_probe_s": self.bus.seconds(), "last_probe_reason": self.reason, "profile": self.profile }),
        );
    }

    fn probe(&mut self, why: &str) {
        let manifest = probe::discover();
        self.probes += 1;
        self.reason = why.to_owned();
        let now = identity(&manifest);
        if now != self.id {
            self.id = now;
            let path = self.data.join(format!("profile-{}.json", self.id));
            self.profile = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
            let known = self.profile.get("programs").and_then(Value::as_object).map_or(0, Map::len);
            self.bus.decided(Layer::Genesis, format!("platform identity {} ({why}); its profile knows {known} programs", self.id));
        }
        let _ = std::fs::write(self.data.join("genesis-manifest.json"), serde_json::to_string_pretty(&manifest).unwrap_or_default());
        self.caps = capabilities(&manifest, &self.id);
        self.publish();
        self.bus.send(Layer::Genesis, Layer::Foundation, "capabilities", self.caps.clone());
        self.bus.send(
            Layer::Genesis,
            Layer::Intelligence,
            "profile",
            json!({ "identity": self.id, "programs": self.profile.get("programs"), "cpu": self.caps["cpu"], "adapters": self.caps["adapters"] }),
        );
    }

    /// What the other layers learned about this machine, kept under its identity.
    fn learn(&mut self, section: &str, body: &Value) {
        let entry = self.profile.entry(section).or_insert_with(|| json!({}));
        if let (Some(into), Some(from)) = (entry.as_object_mut(), body.as_object()) {
            for (k, v) in from {
                into.insert(k.clone(), v.clone());
            }
        }
        let _ = std::fs::write(self.data.join(format!("profile-{}.json", self.id)), serde_json::to_string_pretty(&self.profile).unwrap_or_default());
        self.publish();
    }
}

pub fn run(bus: Bus, rx: Receiver<Message>, data: PathBuf, stop: Arc<AtomicBool>) {
    let mut genesis = Genesis { bus, data, probes: 0, id: String::new(), profile: Map::new(), caps: Value::Null, reason: String::new() };
    genesis.probe("start");
    while !stop.load(Ordering::Relaxed) {
        let Ok(message) = rx.recv_timeout(Duration::from_millis(500)) else { continue };
        match message.topic {
            // Foundation saw hardware the manifest does not have.
            "reprobe" => genesis.probe(message.body["why"].as_str().unwrap_or("asked")),
            "validation" => genesis.learn("observed", &message.body),
            "profile_store" => genesis.learn("programs", &message.body),
            _ => {}
        }
    }
}
