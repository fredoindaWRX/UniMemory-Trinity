//! Genesis, the firmware part: a UEFI program that runs before the operating
//! system. It reads the machine from inside the firmware, reads what the
//! kernel part reported on the last boot, decides the settings for this
//! boot, leaves all of it where the kernel part will find it, and then
//! starts the operating system.
//!
//! The hand-over is two firmware variables under one vendor GUID:
//!   TrinityGenesis     written here each boot, read by the kernel part
//!   TrinityFoundation  written by the kernel part, kept across boots, read here
//! Both are `key=value` lines.

#![no_main]
#![no_std]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use uefi::boot::{LoadImageSource, MemoryType};
use uefi::mem::memory_map::MemoryMap;
use uefi::prelude::*;
use uefi::proto::device_path::build::{media::FilePath, DevicePathBuilder};
use uefi::proto::device_path::{DevicePath, DeviceType, LoadedImageDevicePath};
use uefi::proto::loaded_image::LoadedImage;
use uefi::proto::pi::mp::MpServices;
use uefi::proto::BootPolicy;
use uefi::runtime::{VariableAttributes, VariableVendor};
use uefi::table::cfg::ConfigTableEntry;
use uefi::{guid, println, CStr16};

const VENDOR: VariableVendor = VariableVendor(guid!("7c1e5a2f-93b4-4d11-a0c6-54524e495459"));
const KERNEL: &CStr16 = cstr16!("\\vmlinuz.efi");
const KERNEL_OPTIONS: &CStr16 = cstr16!("initrd=\\initrd.img console=ttyS0 loglevel=4 panic=-1");
const OS_LOADER: &CStr16 = cstr16!("\\EFI\\ubuntu\\shimx64.efi");

fn tsc() -> u64 {
    // SAFETY: the instruction exists on every x86-64 processor.
    unsafe { core::arch::x86_64::_rdtsc() }
}

fn text_variable(name: &CStr16) -> Option<String> {
    let (bytes, _) = runtime::get_variable_boxed(name, &VENDOR).ok()?;
    String::from_utf8(bytes.into_vec()).ok()
}

fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| line.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v.trim()))
}

fn number(text: &str, key: &str) -> Option<u64> {
    value(text, key)?.parse().ok()
}

/// What the firmware knows about this machine, as `key=value` lines.
fn describe(out: &mut String) {
    let _ = writeln!(out, "fw_vendor={}", system::firmware_vendor());
    let _ = writeln!(out, "fw_revision={:#x}", system::firmware_revision());
    let _ = writeln!(out, "uefi={}", system::uefi_revision());

    let secure = runtime::get_variable_boxed(cstr16!("SecureBoot"), &VariableVendor::GLOBAL_VARIABLE).ok().and_then(|(b, _)| b.first().copied());
    let _ = writeln!(out, "secure_boot={}", secure.map_or(-1, i32::from));

    if let Ok(mp) = boot::get_handle_for_protocol::<MpServices>().and_then(boot::open_protocol_exclusive::<MpServices>) {
        if let Ok(count) = mp.get_number_of_processors() {
            let _ = writeln!(out, "cpus={}\ncpus_enabled={}", count.total, count.enabled);
        }
    }

    if let Ok(map) = boot::memory_map(MemoryType::LOADER_DATA) {
        let (mut usable, mut reserved, mut runtime_pages, mut top) = (0u64, 0u64, 0u64, 0u64);
        for d in map.entries() {
            match d.ty {
                MemoryType::CONVENTIONAL | MemoryType::BOOT_SERVICES_CODE | MemoryType::BOOT_SERVICES_DATA | MemoryType::LOADER_CODE | MemoryType::LOADER_DATA => {
                    usable += d.page_count;
                    top = top.max(d.phys_start + d.page_count * 4096);
                }
                MemoryType::RUNTIME_SERVICES_CODE | MemoryType::RUNTIME_SERVICES_DATA => runtime_pages += d.page_count,
                MemoryType::MMIO | MemoryType::MMIO_PORT_SPACE => {}
                _ => reserved += d.page_count,
            }
        }
        let _ = writeln!(out, "mem_usable_mb={}\nmem_reserved_kb={}\nmem_firmware_runtime_kb={}", usable / 256, reserved * 4, runtime_pages * 4);
        let _ = writeln!(out, "mem_top={top:#x}\nmem_map_entries={}", map.entries().len());
    }

    system::with_config_table(|tables| {
        let _ = writeln!(out, "config_tables={}", tables.len());
        for t in tables {
            let name = match t.guid {
                ConfigTableEntry::ACPI2_GUID => "acpi_rsdp",
                ConfigTableEntry::SMBIOS3_GUID => "smbios3",
                ConfigTableEntry::SMBIOS_GUID => "smbios",
                _ => continue,
            };
            let _ = writeln!(out, "{name}={:#x}", t.address as usize);
        }
    });
}

/// The settings for this boot, from what the kernel part saw last time.
fn decide(out: &mut String, last: Option<&str>) {
    let Some(last) = last else {
        // Nothing known yet: sample fast until there is a record.
        let _ = writeln!(out, "foundation_seen=0\nsample_ms=100\nwhy=no report from an earlier boot");
        return;
    };
    let tight = number(last, "tight_samples").unwrap_or(0);
    let samples = number(last, "samples").unwrap_or(0).max(1);
    let holds = number(last, "holds").unwrap_or(0);
    // A boot that was under pressure is watched closely; a calm one cheaply.
    let (sample_ms, why) = if tight * 20 >= samples || holds > 0 { (50, "last boot was under pressure") } else { (250, "last boot was calm") };
    let _ = writeln!(out, "foundation_seen=1\nsample_ms={sample_ms}\nwhy={why}");
    for key in ["boot", "samples", "tight_samples", "holds", "busy_peak", "mem_min_available_mb", "intelligence_seen", "nori_seen"] {
        if let Some(v) = value(last, key) {
            let _ = writeln!(out, "last_{key}={v}");
        }
    }
}

/// Starts the operating system from the volume this program came from: the
/// test VM's kernel when it is there, otherwise the installed system's own
/// boot chain (Nori OS: shim, then GRUB, then its kernel), unchanged.
fn start_kernel() -> uefi::Result {
    match start_file(KERNEL, Some(KERNEL_OPTIONS)) {
        Err(e) if e.status() == Status::NOT_FOUND => {
            println!("  next: {} (no {} on this volume)", OS_LOADER, KERNEL);
            start_file(OS_LOADER, None)
        }
        other => other,
    }
}

fn start_file(file: &CStr16, options: Option<&'static CStr16>) -> uefi::Result {
    let mut storage = Vec::new();
    let image = {
        let own = boot::open_protocol_exclusive::<LoadedImageDevicePath>(boot::image_handle())?;
        let own: &DevicePath = &own;
        let mut builder = DevicePathBuilder::with_vec(&mut storage);
        // The same device, another file.
        for node in own.node_iter().filter(|n| n.device_type() != DeviceType::MEDIA || n.as_enum().is_ok_and(|e| !matches!(e, uefi::proto::device_path::DevicePathNodeEnum::MediaFilePath(_)))) {
            builder = builder.push(&node).map_err(|_| Status::OUT_OF_RESOURCES)?;
        }
        let path = builder.push(&FilePath { path_name: file }).and_then(DevicePathBuilder::finalize).map_err(|_| Status::OUT_OF_RESOURCES)?;
        boot::load_image(boot::image_handle(), LoadImageSource::FromDevicePath { device_path: path, boot_policy: BootPolicy::ExactMatch })?
    };
    if let Some(options) = options {
        let mut loaded = boot::open_protocol_exclusive::<LoadedImage>(image)?;
        // SAFETY: the options are a constant that outlives the image.
        unsafe { loaded.set_load_options(options.as_ptr().cast(), options.num_bytes() as u32) };
    }
    boot::start_image(image)
}

#[entry]
fn main() -> Status {
    let entered = tsc();
    let _ = uefi::helpers::init();

    // Counted in the firmware's own store, so it survives the operating system.
    let boot_count = runtime::get_variable_boxed(cstr16!("TrinityBoot"), &VENDOR).ok().and_then(|(b, _)| Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?))).unwrap_or(0) + 1;
    let kept = VariableAttributes::NON_VOLATILE | VariableAttributes::BOOTSERVICE_ACCESS | VariableAttributes::RUNTIME_ACCESS;
    let _ = runtime::set_variable(cstr16!("TrinityBoot"), &VENDOR, kept, &boot_count.to_le_bytes());

    let last = text_variable(cstr16!("TrinityFoundation"));
    let mut manifest = String::new();
    let _ = writeln!(manifest, "trinity=1\nboot={boot_count}");
    describe(&mut manifest);
    decide(&mut manifest, last.as_deref());
    let _ = writeln!(manifest, "tsc_entry={entered}\ntsc_handoff={}", tsc());

    // For this boot only; the kernel part reads it once it is loaded.
    let handed = runtime::set_variable(cstr16!("TrinityGenesis"), &VENDOR, VariableAttributes::BOOTSERVICE_ACCESS | VariableAttributes::RUNTIME_ACCESS, manifest.as_bytes());

    println!("== Trinity Genesis (firmware) ==");
    for line in manifest.lines() {
        println!("  {line}");
    }
    println!("  handed to the kernel part: {}", if handed.is_ok() { "yes" } else { "NO" });

    match start_kernel() {
        Ok(()) => Status::SUCCESS,
        Err(e) => {
            println!("Trinity Genesis: could not start the operating system: {:?}", e.status());
            e.status()
        }
    }
}
