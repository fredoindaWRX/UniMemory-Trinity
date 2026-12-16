//! The Genesis manifest: what the platform is, as read from firmware and
//! the OS without changing anything. Deliberately excludes serial numbers,
//! UUIDs and asset tags.

use serde::{Deserialize, Serialize};

use crate::ProtocolVersion;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopologyManifest {
    pub protocol: ProtocolVersion,
    pub firmware: Firmware,
    pub acpi_tables: Vec<AcpiTable>,
    pub pcie_ecam: Vec<EcamSegment>,
    pub processors: Vec<SmbiosProcessor>,
    pub cpu: CpuTopology,
    pub memory: Memory,
    pub slots: Vec<Slot>,
    pub gpus: Vec<Gpu>,
    pub volumes: Vec<Volume>,
    /// Anything a probe could not read, and why. Never silently dropped.
    pub gaps: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Firmware {
    /// "uefi", "bios" or "unknown".
    pub kind: String,
    pub secure_boot: Option<bool>,
    pub smbios_version: Option<String>,
    pub bios_vendor: Option<String>,
    pub bios_version: Option<String>,
    pub bios_date: Option<String>,
    pub board_vendor: Option<String>,
    pub board_product: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcpiTable {
    pub signature: String,
    pub length: u32,
    pub revision: u8,
    pub oem_id: String,
    pub oem_table_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EcamSegment {
    pub base_address: u64,
    pub segment: u16,
    pub start_bus: u8,
    pub end_bus: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmbiosProcessor {
    pub socket: Option<String>,
    pub version: Option<String>,
    pub max_speed_mhz: u16,
    pub current_speed_mhz: u16,
    pub cores: u16,
    pub threads: u16,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CpuTopology {
    pub logical_processors: u32,
    pub cores: Vec<Core>,
    pub caches: Vec<Cache>,
    pub numa_nodes: u32,
    /// Local APIC entries the firmware's MADT marks enabled.
    pub madt_enabled_lapics: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Core {
    pub group: u16,
    pub mask: u64,
    pub smt: bool,
    pub efficiency_class: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cache {
    pub level: u8,
    /// "unified", "instruction", "data" or "trace".
    pub kind: String,
    pub size_bytes: u32,
    pub line_size: u16,
    pub associativity: u8,
    pub group: u16,
    pub shared_mask: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Memory {
    pub total_physical_bytes: u64,
    pub available_physical_bytes: u64,
    pub commit_limit_bytes: u64,
    pub modules: Vec<MemoryModule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryModule {
    pub locator: Option<String>,
    pub bank: Option<String>,
    pub size_bytes: u64,
    pub rated_speed_mts: u16,
    pub configured_speed_mts: u16,
    pub part_number: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Slot {
    pub designation: Option<String>,
    pub slot_type: u8,
    pub data_bus_width: u8,
    pub in_use: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Gpu {
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub luid: String,
    pub software: bool,
    pub dedicated_video_bytes: u64,
    pub shared_system_bytes: u64,
    /// OS-granted budget for this process, local (on-card) segment.
    pub local_budget_bytes: Option<u64>,
    pub local_usage_bytes: Option<u64>,
    pub nonlocal_budget_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Volume {
    pub root: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
}
