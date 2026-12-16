//! Windows calls for the observer. Every call here only reads.

use std::collections::HashMap;

use trinity_protocol::observe::{AdapterUse, ProcessUse, Sample};

use crate::instance;

#[link(name = "pdh")]
extern "system" {
    fn PdhOpenQueryW(source: *const u16, user: usize, query: *mut isize) -> u32;
    fn PdhAddEnglishCounterW(query: isize, path: *const u16, user: usize, counter: *mut isize) -> u32;
    fn PdhCollectQueryData(query: isize) -> u32;
    fn PdhGetFormattedCounterArrayW(counter: isize, format: u32, size: *mut u32, count: *mut u32, items: *mut u8) -> u32;
    fn PdhCloseQuery(query: isize) -> u32;
}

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

#[repr(C)]
struct ProcessEntry32W {
    size: u32,
    usage: u32,
    pid: u32,
    default_heap: usize,
    module: u32,
    threads: u32,
    parent: u32,
    priority: i32,
    flags: u32,
    exe: [u16; 260],
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FileTime {
    low: u32,
    high: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
    fn CreateMemoryResourceNotification(kind: u32) -> isize;
    fn QueryMemoryResourceNotification(handle: isize, state: *mut i32) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
    fn Process32FirstW(snapshot: isize, entry: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(snapshot: isize, entry: *mut ProcessEntry32W) -> i32;
    fn CloseHandle(handle: isize) -> i32;
    fn GetCurrentProcess() -> isize;
    fn GetProcessTimes(process: isize, created: *mut FileTime, exited: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
}

const PDH_MORE_DATA: u32 = 0x8000_07D2;
const PDH_FMT_DOUBLE: u32 = 0x200;
const PDH_FMT_LARGE: u32 = 0x400;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Kernel plus user CPU time this process has consumed, in milliseconds.
pub fn own_cpu_ms() -> f64 {
    let mut t = [FileTime::default(); 4];
    let [created, exited, kernel, user] = &mut t;
    // SAFETY: four valid out pointers; the pseudo-handle needs no closing.
    if unsafe { GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user) } == 0 {
        return 0.0;
    }
    let ticks = |f: FileTime| ((f.high as u64) << 32 | f.low as u64) as f64;
    (ticks(t[2]) + ticks(t[3])) / 10_000.0
}

pub struct Observer {
    query: isize,
    process_dedicated: isize,
    process_shared: isize,
    adapter_dedicated: isize,
    adapter_shared: isize,
    engine_util: isize,
    low_memory: isize,
    names: HashMap<u32, String>,
}

impl Drop for Observer {
    fn drop(&mut self) {
        // SAFETY: handles were created by this struct and are closed once.
        unsafe {
            PdhCloseQuery(self.query);
            if self.low_memory != 0 {
                CloseHandle(self.low_memory);
            }
        }
    }
}

impl Observer {
    pub fn open() -> Result<Self, String> {
        let mut query = 0isize;
        // SAFETY: a null data source means live counters; `query` is a valid out pointer.
        let status = unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) };
        if status != 0 {
            return Err(format!("PdhOpenQueryW failed: 0x{status:08X}"));
        }
        let mut this = Self {
            query,
            process_dedicated: 0,
            process_shared: 0,
            adapter_dedicated: 0,
            adapter_shared: 0,
            engine_util: 0,
            // SAFETY: 0 selects the low-memory notification; a failure returns 0.
            low_memory: unsafe { CreateMemoryResourceNotification(0) },
            names: HashMap::new(),
        };
        let add = |path: &str| {
            let mut counter = 0isize;
            // SAFETY: `path` is NUL-terminated and outlives the call.
            let status = unsafe { PdhAddEnglishCounterW(query, wide(path).as_ptr(), 0, &mut counter) };
            if status == 0 {
                Ok(counter)
            } else {
                Err(format!("counter {path} unavailable: 0x{status:08X}"))
            }
        };
        this.process_dedicated = add(r"\GPU Process Memory(*)\Dedicated Usage")?;
        this.process_shared = add(r"\GPU Process Memory(*)\Shared Usage")?;
        this.adapter_dedicated = add(r"\GPU Adapter Memory(*)\Dedicated Usage")?;
        this.adapter_shared = add(r"\GPU Adapter Memory(*)\Shared Usage")?;
        this.engine_util = add(r"\GPU Engine(*)\Utilization Percentage")?;
        Ok(this)
    }

    pub fn collect(&mut self) {
        // SAFETY: `query` is open for the life of `self`.
        unsafe { PdhCollectQueryData(self.query) };
    }

    /// All instances of one counter as `(instance name, value)`.
    fn values(&self, counter: isize, format: u32) -> Vec<(String, f64)> {
        const ITEM: usize = 24; // name pointer, status + padding, 8-byte value
        let (mut size, mut count) = (0u32, 0u32);
        // SAFETY: the sizing call writes only `size` and `count`; the second
        // call writes at most `size` bytes into an 8-aligned buffer, and the
        // name pointers it returns point inside that same buffer.
        unsafe {
            if PdhGetFormattedCounterArrayW(counter, format, &mut size, &mut count, std::ptr::null_mut()) != PDH_MORE_DATA {
                return Vec::new();
            }
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            let base = buf.as_mut_ptr().cast::<u8>();
            if PdhGetFormattedCounterArrayW(counter, format, &mut size, &mut count, base) != 0 {
                return Vec::new();
            }
            (0..count as usize)
                .filter_map(|i| {
                    let item = base.add(i * ITEM);
                    let name_ptr = item.cast::<*const u16>().read();
                    let status = item.add(8).cast::<u32>().read();
                    if name_ptr.is_null() || status != 0 {
                        return None;
                    }
                    let mut len = 0;
                    while name_ptr.add(len).read() != 0 {
                        len += 1;
                    }
                    let name = String::from_utf16_lossy(std::slice::from_raw_parts(name_ptr, len));
                    let value = if format == PDH_FMT_LARGE {
                        item.add(16).cast::<i64>().read() as f64
                    } else {
                        item.add(16).cast::<f64>().read()
                    };
                    Some((name, value))
                })
                .collect()
        }
    }

    fn refresh_names(&mut self) {
        self.names.clear();
        // SAFETY: the snapshot handle is checked and closed; `entry.size` is
        // set as the API requires.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(2, 0);
            if snapshot == -1 {
                return;
            }
            let mut entry: ProcessEntry32W = std::mem::zeroed();
            entry.size = std::mem::size_of::<ProcessEntry32W>() as u32;
            let mut more = Process32FirstW(snapshot, &mut entry);
            while more != 0 {
                let end = entry.exe.iter().position(|&c| c == 0).unwrap_or(entry.exe.len());
                self.names.insert(entry.pid, String::from_utf16_lossy(&entry.exe[..end]));
                more = Process32NextW(snapshot, &mut entry);
            }
            CloseHandle(snapshot);
        }
    }

    pub fn sample(&mut self, t_ms: u64, top: usize) -> Sample {
        self.collect();
        let mut adapters: HashMap<String, AdapterUse> = HashMap::new();
        for (counter, shared) in [(self.adapter_dedicated, false), (self.adapter_shared, true)] {
            for (name, value) in self.values(counter, PDH_FMT_LARGE) {
                let Some(inst) = instance::parse(&name) else { continue };
                let entry = adapters.entry(inst.luid.clone()).or_insert(AdapterUse { luid: inst.luid, dedicated_bytes: 0, shared_bytes: 0 });
                *(if shared { &mut entry.shared_bytes } else { &mut entry.dedicated_bytes }) += value.max(0.0) as u64;
            }
        }
        let mut processes: HashMap<(u32, String), ProcessUse> = HashMap::new();
        fn slot(map: &mut HashMap<(u32, String), ProcessUse>, pid: u32, luid: String) -> &mut ProcessUse {
            map.entry((pid, luid.clone())).or_insert(ProcessUse {
                pid,
                name: String::new(),
                luid,
                dedicated_bytes: 0,
                shared_bytes: 0,
                gpu_util_percent: 0.0,
            })
        }
        for (counter, shared) in [(self.process_dedicated, false), (self.process_shared, true)] {
            for (name, value) in self.values(counter, PDH_FMT_LARGE) {
                let Some(instance::Instance { pid: Some(pid), luid }) = instance::parse(&name) else { continue };
                let entry = slot(&mut processes, pid, luid);
                *(if shared { &mut entry.shared_bytes } else { &mut entry.dedicated_bytes }) += value.max(0.0) as u64;
            }
        }
        for (name, value) in self.values(self.engine_util, PDH_FMT_DOUBLE) {
            let Some(instance::Instance { pid: Some(pid), luid }) = instance::parse(&name) else { continue };
            slot(&mut processes, pid, luid).gpu_util_percent += value.max(0.0);
        }
        let mut processes: Vec<ProcessUse> = processes
            .into_values()
            .filter(|p| p.dedicated_bytes > 0 || p.shared_bytes > 0 || p.gpu_util_percent > 0.0)
            .collect();
        processes.sort_by(|a, b| b.dedicated_bytes.cmp(&a.dedicated_bytes).then(a.pid.cmp(&b.pid)));
        processes.truncate(top);
        if processes.iter().any(|p| !self.names.contains_key(&p.pid)) {
            self.refresh_names();
        }
        for p in &mut processes {
            p.name = self.names.get(&p.pid).cloned().unwrap_or_default();
        }
        let mut adapters: Vec<AdapterUse> = adapters.into_values().collect();
        adapters.sort_by(|a, b| a.luid.cmp(&b.luid));

        let mut status: MemoryStatusEx = unsafe { std::mem::zeroed() };
        status.length = std::mem::size_of::<MemoryStatusEx>() as u32;
        let mut low = 0i32;
        // SAFETY: `status.length` is set; `low` is a valid out pointer and the
        // handle is only queried when it was created.
        let low_memory = unsafe {
            GlobalMemoryStatusEx(&mut status);
            (self.low_memory != 0 && QueryMemoryResourceNotification(self.low_memory, &mut low) != 0).then_some(low != 0)
        };
        Sample {
            t_ms,
            available_ram_bytes: status.avail_phys,
            available_commit_bytes: status.avail_page_file,
            low_memory,
            adapters,
            processes,
        }
    }
}
