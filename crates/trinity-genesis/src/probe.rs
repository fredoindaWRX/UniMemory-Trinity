//! The OS calls. Every function here only reads.

use trinity_protocol::topology::{
    Cache, Core, CpuTopology, Gpu, Memory, TopologyManifest, Volume,
};
use trinity_protocol::PROTOCOL_VERSION;
use windows::core::Interface;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter3, IDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP,
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO,
};

use crate::tables;

#[repr(C)]
struct MemoryStatusEx {
    length: u32,
    memory_load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page_file: u64,
    avail_page_file: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_extended_virtual: u64,
}

#[link(name = "kernel32")]
extern "system" {
    fn EnumSystemFirmwareTables(provider: u32, buffer: *mut u8, size: u32) -> u32;
    fn GetSystemFirmwareTable(provider: u32, id: u32, buffer: *mut u8, size: u32) -> u32;
    fn GetFirmwareType(kind: *mut u32) -> i32;
    fn GetLogicalProcessorInformationEx(relationship: u32, buffer: *mut u8, length: *mut u32) -> i32;
    fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
    fn GetDiskFreeSpaceExW(dir: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn RegGetValueW(
        key: isize,
        subkey: *const u16,
        value: *const u16,
        flags: u32,
        kind: *mut u32,
        data: *mut u8,
        length: *mut u32,
    ) -> i32;
}

const ACPI: u32 = u32::from_be_bytes(*b"ACPI");
const RSMB: u32 = u32::from_be_bytes(*b"RSMB");

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn firmware_table(provider: u32, id: u32) -> Option<Vec<u8>> {
    // SAFETY: a null buffer with size 0 asks for the required size; the
    // second call writes at most `buf.len()` bytes into `buf`.
    unsafe {
        let need = GetSystemFirmwareTable(provider, id, std::ptr::null_mut(), 0);
        if need == 0 {
            return None;
        }
        let mut buf = vec![0u8; need as usize];
        let got = GetSystemFirmwareTable(provider, id, buf.as_mut_ptr(), need);
        (got != 0 && got <= need).then(|| {
            buf.truncate(got as usize);
            buf
        })
    }
}

fn acpi_table_ids() -> Vec<u32> {
    // SAFETY: same size-then-fill contract as above.
    unsafe {
        let need = EnumSystemFirmwareTables(ACPI, std::ptr::null_mut(), 0);
        let mut buf = vec![0u8; need as usize];
        let got = EnumSystemFirmwareTables(ACPI, buf.as_mut_ptr(), need);
        buf.truncate((got.min(need)) as usize);
        buf.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect()
    }
}

fn secure_boot() -> Option<bool> {
    const HKLM: isize = 0x8000_0002u32 as i32 as isize;
    const RRF_RT_REG_DWORD: u32 = 0x10;
    let mut value = 0u32;
    let mut len = 4u32;
    // SAFETY: `value` is a 4-byte buffer and `len` says so.
    let status = unsafe {
        RegGetValueW(
            HKLM,
            wide(r"SYSTEM\CurrentControlSet\Control\SecureBoot\State").as_ptr(),
            wide("UEFISecureBootEnabled").as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut value as *mut u32).cast(),
            &mut len,
        )
    };
    (status == 0).then_some(value != 0)
}

fn cpu(gaps: &mut Vec<String>) -> CpuTopology {
    const RELATION_ALL: u32 = 0xFFFF;
    let mut cpu = CpuTopology::default();
    let mut len = 0u32;
    // SAFETY: first call reports the size; second fills at most `len` bytes.
    let buf = unsafe {
        GetLogicalProcessorInformationEx(RELATION_ALL, std::ptr::null_mut(), &mut len);
        let mut buf = vec![0u8; len as usize];
        if len == 0 || GetLogicalProcessorInformationEx(RELATION_ALL, buf.as_mut_ptr(), &mut len) == 0 {
            gaps.push("cpu topology: GetLogicalProcessorInformationEx failed".into());
            return cpu;
        }
        buf.truncate(len as usize);
        buf
    };
    let u16_at = |r: &[u8], o: usize| u16::from_le_bytes([r[o], r[o + 1]]);
    let u32_at = |r: &[u8], o: usize| u32::from_le_bytes(r[o..o + 4].try_into().unwrap());
    let u64_at = |r: &[u8], o: usize| u64::from_le_bytes(r[o..o + 8].try_into().unwrap());
    let mut o = 0;
    while o + 8 <= buf.len() {
        let size = u32_at(&buf, o + 4) as usize;
        if size < 8 || o + size > buf.len() {
            break;
        }
        let r = &buf[o..o + size];
        // Offsets follow SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX on x64.
        match u32_at(r, 0) {
            0 if size >= 48 => {
                let mask = u64_at(r, 32);
                cpu.logical_processors += mask.count_ones();
                cpu.cores.push(Core {
                    group: u16_at(r, 40),
                    mask,
                    smt: r[8] & 1 == 1,
                    efficiency_class: r[9],
                });
            }
            1 => cpu.numa_nodes += 1,
            2 if size >= 52 => cpu.caches.push(Cache {
                level: r[8],
                kind: ["unified", "instruction", "data", "trace"]
                    .get(u32_at(r, 16) as usize)
                    .copied()
                    .unwrap_or("unknown")
                    .to_string(),
                size_bytes: u32_at(r, 12),
                line_size: u16_at(r, 10),
                associativity: r[9],
                group: u16_at(r, 48),
                shared_mask: u64_at(r, 40),
            }),
            _ => {}
        }
        o += size;
    }
    cpu
}

fn gpus(gaps: &mut Vec<String>) -> Vec<Gpu> {
    let mut out = Vec::new();
    // SAFETY: plain COM calls on interfaces owned by this function.
    unsafe {
        let factory: IDXGIFactory1 = match CreateDXGIFactory1() {
            Ok(f) => f,
            Err(e) => {
                gaps.push(format!("gpus: CreateDXGIFactory1 failed: {e}"));
                return out;
            }
        };
        let mut index = 0;
        while let Ok(adapter) = factory.EnumAdapters1(index) {
            index += 1;
            let Ok(desc) = adapter.GetDesc1() else { continue };
            let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..end]);
            let budget = |group: DXGI_MEMORY_SEGMENT_GROUP| {
                let adapter3 = adapter.cast::<IDXGIAdapter3>().ok()?;
                let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                adapter3.QueryVideoMemoryInfo(0, group, &mut info).ok()?;
                Some(info)
            };
            let local = budget(DXGI_MEMORY_SEGMENT_GROUP_LOCAL);
            if local.is_none() {
                gaps.push(format!("gpu '{name}': video memory budget unavailable"));
            }
            out.push(Gpu {
                name,
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
                luid: format!("{:08X}:{:08X}", desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart),
                software: desc.Flags & 2 != 0,
                dedicated_video_bytes: desc.DedicatedVideoMemory as u64,
                shared_system_bytes: desc.SharedSystemMemory as u64,
                local_budget_bytes: local.map(|i| i.Budget),
                local_usage_bytes: local.map(|i| i.CurrentUsage),
                nonlocal_budget_bytes: budget(DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL).map(|i| i.Budget),
            });
        }
    }
    out
}

pub fn discover() -> TopologyManifest {
    let mut gaps = Vec::new();

    let smbios = match firmware_table(RSMB, 0) {
        Some(raw) => tables::smbios(&raw),
        None => {
            gaps.push("smbios: raw table unavailable".into());
            tables::Smbios::default()
        }
    };
    let mut firmware = smbios.firmware;
    let mut kind = 0u32;
    // SAFETY: `kind` is a valid out pointer.
    firmware.kind = match (unsafe { GetFirmwareType(&mut kind) } != 0, kind) {
        (true, 1) => "bios",
        (true, 2) => "uefi",
        _ => "unknown",
    }
    .to_string();
    firmware.secure_boot = secure_boot();
    if firmware.secure_boot.is_none() {
        gaps.push("secure boot state: registry value not readable".into());
    }

    let mut cpu = cpu(&mut gaps);
    let mut acpi_tables = Vec::new();
    let mut pcie_ecam = Vec::new();
    let ids = acpi_table_ids();
    if ids.is_empty() {
        gaps.push("acpi: no tables enumerated".into());
    }
    for id in ids {
        let Some(table) = firmware_table(ACPI, id) else { continue };
        let Some(header) = tables::acpi_header(&table) else { continue };
        match header.signature.as_str() {
            "MCFG" => pcie_ecam = tables::mcfg_segments(&table),
            "APIC" => cpu.madt_enabled_lapics = Some(tables::madt_enabled_lapics(&table)),
            _ => {}
        }
        acpi_tables.push(header);
    }
    if acpi_tables.iter().filter(|t| t.signature == "SSDT").count() > 0 {
        gaps.push("acpi: Windows returns only the first table per signature, so later SSDTs are not listed".into());
    }
    if !acpi_tables.iter().any(|t| t.signature == "SRAT") {
        gaps.push("acpi: no SRAT, so memory is a single NUMA domain as far as firmware says".into());
    }

    let mut status = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };
    // SAFETY: `status.length` is set as the API requires.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        gaps.push("memory: GlobalMemoryStatusEx failed".into());
    }

    let mut volumes = Vec::new();
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: all three out pointers are valid u64s.
    if unsafe { GetDiskFreeSpaceExW(wide("C:\\").as_ptr(), &mut avail, &mut total, &mut free) } != 0 {
        volumes.push(Volume { root: "C:\\".into(), total_bytes: total, free_bytes: free });
    }
    gaps.push("pcie: negotiated link width and speed per device need configuration-space reads, which user mode cannot do".into());
    gaps.push("storage: only the system volume is sized; drive bus type and queue depth are not probed yet".into());

    TopologyManifest {
        protocol: PROTOCOL_VERSION,
        firmware,
        acpi_tables,
        pcie_ecam,
        processors: smbios.processors,
        cpu,
        memory: Memory {
            total_physical_bytes: status.total_phys,
            available_physical_bytes: status.avail_phys,
            commit_limit_bytes: status.total_page_file,
            modules: smbios.modules,
        },
        slots: smbios.slots,
        gpus: gpus(&mut gaps),
        volumes,
        gaps,
    }
}
