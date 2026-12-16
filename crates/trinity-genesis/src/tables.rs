//! Pure parsers for firmware tables. No OS calls, so they are testable
//! with synthetic bytes. Malformed input yields fewer results, never a panic.

use trinity_protocol::topology::{
    AcpiTable, EcamSegment, Firmware, MemoryModule, Slot, SmbiosProcessor,
};

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}
fn ascii(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string()
}

pub const ACPI_HEADER_LEN: usize = 36;

pub fn acpi_header(table: &[u8]) -> Option<AcpiTable> {
    if table.len() < ACPI_HEADER_LEN {
        return None;
    }
    Some(AcpiTable {
        signature: ascii(&table[0..4]),
        length: u32_at(table, 4)?,
        revision: table[8],
        oem_id: ascii(&table[10..16]),
        oem_table_id: ascii(&table[16..24]),
    })
}

/// MCFG: where PCIe configuration space is memory-mapped.
pub fn mcfg_segments(table: &[u8]) -> Vec<EcamSegment> {
    let body = table.get(ACPI_HEADER_LEN + 8..).unwrap_or(&[]);
    body.chunks_exact(16)
        .filter_map(|e| {
            Some(EcamSegment {
                base_address: u64_at(e, 0)?,
                segment: u16_at(e, 8)?,
                start_bus: e[10],
                end_bus: e[11],
            })
        })
        .collect()
}

/// MADT ("APIC"): count of processor entries the firmware marks enabled.
pub fn madt_enabled_lapics(table: &[u8]) -> u32 {
    let mut count = 0;
    let mut o = ACPI_HEADER_LEN + 8;
    while let (Some(&kind), Some(&len)) = (table.get(o), table.get(o + 1)) {
        let len = len as usize;
        if len < 2 || o + len > table.len() {
            break;
        }
        let flags = match kind {
            0 => u32_at(table, o + 4),
            9 => u32_at(table, o + 8),
            _ => None,
        };
        if flags.is_some_and(|f| f & 1 == 1) {
            count += 1;
        }
        o += len;
    }
    count
}

#[derive(Default)]
pub struct Smbios {
    pub firmware: Firmware,
    pub processors: Vec<SmbiosProcessor>,
    pub modules: Vec<MemoryModule>,
    pub slots: Vec<Slot>,
}

struct Structure<'a> {
    kind: u8,
    formatted: &'a [u8],
    strings: Vec<&'a [u8]>,
}

impl Structure<'_> {
    /// SMBIOS strings are 1-indexed; 0 means "none".
    fn string(&self, field: usize) -> Option<String> {
        let index = *self.formatted.get(field)? as usize;
        let text = ascii(self.strings.get(index.checked_sub(1)?)?);
        (!text.is_empty()).then_some(text)
    }
    fn byte(&self, o: usize) -> u8 {
        self.formatted.get(o).copied().unwrap_or(0)
    }
    fn word(&self, o: usize) -> u16 {
        u16_at(self.formatted, o).unwrap_or(0)
    }
}

fn structures(mut data: &[u8]) -> Vec<Structure<'_>> {
    let mut out = Vec::new();
    while data.len() >= 4 {
        let len = data[1] as usize;
        if len < 4 || len > data.len() {
            break;
        }
        let (formatted, mut rest) = data.split_at(len);
        let mut strings = Vec::new();
        // The string area ends with an empty string (a double NUL).
        loop {
            let Some(end) = rest.iter().position(|&c| c == 0) else {
                return out;
            };
            let s = &rest[..end];
            rest = &rest[end + 1..];
            if s.is_empty() {
                if strings.is_empty() && rest.first() == Some(&0) {
                    rest = &rest[1..];
                }
                break;
            }
            strings.push(s);
        }
        let kind = formatted[0];
        out.push(Structure { kind, formatted, strings });
        if kind == 127 {
            break;
        }
        data = rest;
    }
    out
}

/// Parse the buffer returned by `GetSystemFirmwareTable('RSMB', 0)`.
/// Serial numbers, UUIDs and asset tags are deliberately not read.
pub fn smbios(raw: &[u8]) -> Smbios {
    let mut out = Smbios::default();
    if raw.len() < 8 {
        return out;
    }
    out.firmware.smbios_version = Some(format!("{}.{}", raw[1], raw[2]));
    let declared = u32_at(raw, 4).unwrap_or(0) as usize;
    let data = &raw[8..(8 + declared).min(raw.len())];
    for s in structures(data) {
        match s.kind {
            0 => {
                out.firmware.bios_vendor = s.string(4);
                out.firmware.bios_version = s.string(5);
                out.firmware.bios_date = s.string(8);
            }
            2 => {
                out.firmware.board_vendor = s.string(4);
                out.firmware.board_product = s.string(5);
            }
            4 => out.processors.push(SmbiosProcessor {
                socket: s.string(4),
                version: s.string(0x10),
                max_speed_mhz: s.word(0x14),
                current_speed_mhz: s.word(0x16),
                cores: if s.byte(0x23) == 0xFF { s.word(0x2A) } else { s.byte(0x23) as u16 },
                threads: if s.byte(0x25) == 0xFF { s.word(0x2E) } else { s.byte(0x25) as u16 },
            }),
            9 => out.slots.push(Slot {
                designation: s.string(4),
                slot_type: s.byte(5),
                data_bus_width: s.byte(6),
                in_use: match s.byte(7) {
                    3 => Some(false),
                    4 => Some(true),
                    _ => None,
                },
            }),
            17 => {
                let size = s.word(0x0C);
                let size_bytes = match size {
                    0 | 0xFFFF => 0,
                    0x7FFF => (u32_at(s.formatted, 0x1C).unwrap_or(0) as u64) << 20,
                    kb if kb & 0x8000 != 0 => ((kb & 0x7FFF) as u64) << 10,
                    mb => (mb as u64) << 20,
                };
                if size_bytes > 0 {
                    out.modules.push(MemoryModule {
                        locator: s.string(0x10),
                        bank: s.string(0x11),
                        size_bytes,
                        rated_speed_mts: s.word(0x15),
                        configured_speed_mts: s.word(0x20),
                        part_number: s.string(0x1A),
                    });
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acpi(sig: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut t = vec![0u8; ACPI_HEADER_LEN];
        t[0..4].copy_from_slice(sig);
        t[4..8].copy_from_slice(&((ACPI_HEADER_LEN + body.len()) as u32).to_le_bytes());
        t[8] = 3;
        t[10..16].copy_from_slice(b"VENDOR");
        t[16..24].copy_from_slice(b"TABLE   ");
        t.extend_from_slice(body);
        t
    }

    #[test]
    fn header_fields() {
        let h = acpi_header(&acpi(b"MCFG", &[])).unwrap();
        assert_eq!((h.signature.as_str(), h.revision, h.oem_table_id.as_str()), ("MCFG", 3, "TABLE"));
        assert!(acpi_header(&[0; 10]).is_none());
    }

    #[test]
    fn mcfg_entry() {
        let mut body = vec![0u8; 8];
        body.extend_from_slice(&0xE000_0000u64.to_le_bytes());
        body.extend_from_slice(&[0, 0, 0, 0xFF, 0, 0, 0, 0]);
        let segs = mcfg_segments(&acpi(b"MCFG", &body));
        assert_eq!(segs.len(), 1);
        assert_eq!((segs[0].base_address, segs[0].start_bus, segs[0].end_bus), (0xE000_0000, 0, 0xFF));
    }

    #[test]
    fn madt_counts_only_enabled_and_survives_truncation() {
        let mut body = vec![0u8; 8];
        body.extend_from_slice(&[0, 8, 0, 0, 1, 0, 0, 0]); // enabled
        body.extend_from_slice(&[0, 8, 1, 1, 0, 0, 0, 0]); // disabled
        body.extend_from_slice(&[1, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // IO APIC
        body.extend_from_slice(&[9, 16, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]); // x2APIC enabled
        body.extend_from_slice(&[0, 8, 3]); // truncated entry
        assert_eq!(madt_enabled_lapics(&acpi(b"APIC", &body)), 2);
    }

    fn structure(kind: u8, len: usize, set: &[(usize, u8)], strings: &[&str]) -> Vec<u8> {
        let mut s = vec![0u8; len];
        s[0] = kind;
        s[1] = len as u8;
        for &(o, v) in set {
            s[o] = v;
        }
        for t in strings {
            s.extend_from_slice(t.as_bytes());
            s.push(0);
        }
        s.push(0);
        if strings.is_empty() {
            s.push(0);
        }
        s
    }

    #[test]
    fn smbios_bios_memory_and_slots() {
        let mut data = structure(0, 0x18, &[(4, 1), (5, 2), (8, 3)], &["Vendor", "F41a", "03/10/2026"]);
        // 16 GiB module: size 0x4000 MB, rated 6000, configured 6000.
        data.extend(structure(
            17,
            0x28,
            &[(0x0C, 0x00), (0x0D, 0x40), (0x10, 1), (0x15, 0x70), (0x16, 0x17), (0x20, 0x70), (0x21, 0x17)],
            &["DIMM 1"],
        ));
        data.extend(structure(17, 0x28, &[], &[])); // empty socket
        data.extend(structure(9, 0x11, &[(4, 1), (5, 0xA5), (6, 0x0D), (7, 4)], &["PCIEX16"]));
        data.extend(structure(127, 4, &[], &[]));
        let mut raw = vec![0, 3, 8, 0];
        raw.extend_from_slice(&(data.len() as u32).to_le_bytes());
        raw.extend(data);

        let s = smbios(&raw);
        assert_eq!(s.firmware.smbios_version.as_deref(), Some("3.8"));
        assert_eq!(s.firmware.bios_version.as_deref(), Some("F41a"));
        assert_eq!(s.modules.len(), 1);
        assert_eq!(s.modules[0].size_bytes, 16 << 30);
        assert_eq!(s.modules[0].configured_speed_mts, 6000);
        assert_eq!(s.modules[0].locator.as_deref(), Some("DIMM 1"));
        assert_eq!(s.slots.len(), 1);
        assert_eq!(s.slots[0].in_use, Some(true));
    }

    #[test]
    fn smbios_garbage_does_not_panic() {
        smbios(&[]);
        smbios(&[0, 3, 8, 0, 0xFF, 0xFF, 0xFF, 0xFF, 17, 200, 0]);
        smbios(&[0, 3, 8, 0, 4, 0, 0, 0, 4, 4, 0, 0]);
    }
}
