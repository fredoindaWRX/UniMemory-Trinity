//! Trinity resource protocol, version 0.1.
//!
//! One vocabulary shared by the three layers (Genesis, Foundation,
//! Intelligence) plus the lending decision model. Nothing in this crate
//! touches hardware: it is types and arithmetic only.

pub mod lending;
pub mod observe;
pub mod proof;
pub mod sim;
pub mod topology;

use serde::{Deserialize, Serialize};

/// Bumped on any incompatible change to a serialized type. A reader must
/// refuse a manifest or contract whose `major` differs from its own.
pub const PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion { major: 0, minor: 1 };

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolVersion {
    pub major: u16,
    pub minor: u16,
}

impl ProtocolVersion {
    pub fn can_read(self, other: ProtocolVersion) -> bool {
        self.major == other.major
    }
}

/// Same three modes as UniMemory 0.1 (`UM_OFF`, `UM_SHADOW`, `UM_ON`).
/// In `Shadow` every decision is computed and logged but the effective
/// action is always the application's own baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Off,
    Shadow,
    On,
}

impl Mode {
    /// Same rule as UniMemory's `um_mode_from_text`: at most 16 bytes,
    /// trailing CR, LF, space and tab ignored, then exactly `ON` or
    /// `SHADOW` in upper case. Anything else is `Off`.
    pub fn from_um_text(text: &[u8]) -> Mode {
        if text.len() > 16 {
            return Mode::Off;
        }
        let end = text.iter().rposition(|c| !matches!(c, b'\r' | b'\n' | b' ' | b'\t')).map_or(0, |i| i + 1);
        match &text[..end] {
            b"ON" => Mode::On,
            b"SHADOW" => Mode::Shadow,
            _ => Mode::Off,
        }
    }

    /// Read the mode file the UniMemory control panel writes. Like
    /// `um_read_mode`, only the first 17 bytes are read, and a missing or
    /// unreadable file means `Off`.
    pub fn read_um_file(path: &std::path::Path) -> Mode {
        use std::io::Read;
        let mut buf = Vec::with_capacity(17);
        match std::fs::File::open(path).map(|f| f.take(17).read_to_end(&mut buf)) {
            Ok(Ok(_)) => Mode::from_um_text(&buf),
            _ => Mode::Off,
        }
    }

    /// The numeric value UniMemory uses (`UM_OFF`, `UM_SHADOW`, `UM_ON`).
    pub fn um_value(self) -> u32 {
        match self {
            Mode::Off => 0,
            Mode::Shadow => 1,
            Mode::On => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    /// Firmware-derived facts. Static for a boot.
    Genesis,
    /// Operating-system observations. Sampled.
    Foundation,
    /// Application-declared intent. Advisory until verified against Foundation.
    Intelligence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    CpuTime,
    GpuTime,
    SystemMemory,
    VideoMemory,
    LinkBandwidth,
    StorageIo,
    /// Work that someone has promised to do later to undo a loan.
    RecoveryObligation,
}

/// A quantity with stated uncertainty. `std` is one standard deviation of
/// the estimate; a measured median with its spread, or a guess with a wide one.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Estimate {
    pub mean: f64,
    pub std: f64,
}

impl Estimate {
    pub const ZERO: Estimate = Estimate { mean: 0.0, std: 0.0 };

    pub fn new(mean: f64, std: f64) -> Self {
        Self { mean, std: std.abs() }
    }

    pub fn exact(mean: f64) -> Self {
        Self { mean, std: 0.0 }
    }

    pub fn scale(self, k: f64) -> Self {
        Self::new(self.mean * k, self.std * k)
    }

    /// Sum or difference of two estimates assumed independent.
    pub fn combine(self, other: Estimate, sign: f64) -> Self {
        Self::new(
            self.mean + sign * other.mean,
            (self.std * self.std + other.std * other.std).sqrt(),
        )
    }
}

/// Where a number came from. Simulated and declared values must never be
/// reported as measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    Measured,
    Declared,
    Modelled,
}
