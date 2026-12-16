//! Foundation observations: what the OS reports about live resource use.
//! Read-only samples; nothing here is a command.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    /// Milliseconds since the observer started.
    pub t_ms: u64,
    pub available_ram_bytes: u64,
    pub available_commit_bytes: u64,
    /// Windows' own low-memory signal, if it could be read.
    pub low_memory: Option<bool>,
    pub adapters: Vec<AdapterUse>,
    /// Processes holding GPU memory, largest first.
    pub processes: Vec<ProcessUse>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdapterUse {
    /// Same `HHHHHHHH:LLLLLLLL` form as the Genesis manifest.
    pub luid: String,
    pub dedicated_bytes: u64,
    pub shared_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessUse {
    pub pid: u32,
    pub name: String,
    pub luid: String,
    pub dedicated_bytes: u64,
    pub shared_bytes: u64,
    /// Sum over this process's engines on the adapter; can exceed 100.
    pub gpu_util_percent: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObserverSummary {
    pub samples: u64,
    pub wall_ms: u64,
    pub observer_cpu_ms: f64,
    /// Observer CPU time as a share of one core.
    pub observer_core_percent: f64,
}
