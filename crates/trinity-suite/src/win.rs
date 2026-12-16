//! The Windows calls the layers need beyond the observer's.

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// The process whose window the person is using.
pub fn foreground_pid() -> Option<u32> {
    let mut pid = 0u32;
    // SAFETY: a window handle from the system and a valid out pointer.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

/// Processor use of the whole PC between two calls, in percent.
#[derive(Default)]
pub struct CpuMeter {
    last: Option<(u64, u64)>,
}

impl CpuMeter {
    pub fn percent(&mut self) -> f64 {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: writes the three structures given.
        if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
            return 0.0;
        }
        let ticks = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
        // Kernel time includes idle time.
        let now = (ticks(idle), ticks(kernel) + ticks(user));
        let percent = match self.last {
            Some((idle0, all0)) if now.1 > all0 => 100.0 * (1.0 - (now.0 - idle0) as f64 / (now.1 - all0) as f64),
            _ => 0.0,
        };
        self.last = Some(now);
        percent.clamp(0.0, 100.0)
    }
}

/// What a process had before it was held back, to put back.
pub struct Held {
    priority: u32,
}

fn open(pid: u32) -> Option<HANDLE> {
    // SAFETY: plain call; the handle is closed by the caller.
    unsafe { OpenProcess(PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()
}

fn speed(handle: HANDLE, held_back: bool) -> bool {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: if held_back { PROCESS_POWER_THROTTLING_EXECUTION_SPEED } else { 0 },
        StateMask: if held_back { PROCESS_POWER_THROTTLING_EXECUTION_SPEED } else { 0 },
    };
    // SAFETY: the structure is the one this information class takes.
    unsafe { SetProcessInformation(handle, ProcessPowerThrottling, std::ptr::from_ref(&state).cast(), std::mem::size_of_val(&state) as u32) }.is_ok()
}

/// Holds a background process back: below-normal priority and Windows'
/// efficiency mode. Both are undone by [`release`]. Fails for processes
/// this user may not change.
pub fn hold_back(pid: u32) -> Option<Held> {
    let handle = open(pid)?;
    // SAFETY: a handle of ours with the rights asked above.
    unsafe {
        let priority = GetPriorityClass(handle);
        let ok = priority != 0 && SetPriorityClass(handle, BELOW_NORMAL_PRIORITY_CLASS).is_ok() && speed(handle, true);
        let _ = CloseHandle(handle);
        ok.then_some(Held { priority })
    }
}

pub fn release(pid: u32, held: &Held) {
    let Some(handle) = open(pid) else { return };
    // SAFETY: as in `hold_back`.
    unsafe {
        speed(handle, false);
        let _ = SetPriorityClass(handle, PROCESS_CREATION_FLAGS(held.priority));
        let _ = CloseHandle(handle);
    }
}

/// The PC's memory: physical and commit (what programs may still be promised).
pub struct MemoryStatus {
    pub available: u64,
    pub total: u64,
    pub commit_available: u64,
    pub commit_total: u64,
}

pub fn memory_status() -> Option<MemoryStatus> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut s = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: the structure carries its own size.
    unsafe { GlobalMemoryStatusEx(&mut s) }.ok()?;
    Some(MemoryStatus { available: s.ullAvailPhys, total: s.ullTotalPhys, commit_available: s.ullAvailPageFile, commit_total: s.ullTotalPageFile })
}

/// One running process and the memory it holds.
#[derive(Clone)]
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    pub name: String,
    /// Full path of its program; empty when Windows will not say.
    pub path: String,
    /// Memory only this process holds (commit it uses).
    pub private_bytes: u64,
    pub working_set: u64,
    /// When it started, in 100 ns units; tells a real parent from a reused number.
    pub created: u64,
}

/// Every process, with what can be read about it without special rights.
pub fn processes() -> Vec<Process> {
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};

    let mut out = Vec::new();
    // SAFETY: a snapshot handle we close below.
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else { return out };
    let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    // SAFETY: the entry carries its own size.
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok();
    while more {
        let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
        let mut p = Process {
            pid: entry.th32ProcessID,
            parent: entry.th32ParentProcessID,
            name: String::from_utf16_lossy(&entry.szExeFile[..len]),
            path: String::new(),
            private_bytes: 0,
            working_set: 0,
            created: 0,
        };
        // SAFETY: plain call; closed below.
        if let Ok(h) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, p.pid) } {
            let mut counters = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
            let mut buf = [0u16; 520];
            let mut size = buf.len() as u32;
            let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
            // SAFETY: each call writes only the buffer or structure it is given.
            unsafe {
                if K32GetProcessMemoryInfo(h, std::ptr::from_mut(&mut counters).cast::<PROCESS_MEMORY_COUNTERS>(), counters.cb).as_bool() {
                    p.private_bytes = counters.PrivateUsage as u64;
                    p.working_set = counters.WorkingSetSize as u64;
                }
                if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut size).is_ok() {
                    p.path = String::from_utf16_lossy(&buf[..size as usize]);
                }
                if GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).is_ok() {
                    p.created = u64::from(c.dwHighDateTime) << 32 | u64::from(c.dwLowDateTime);
                }
                let _ = CloseHandle(h);
            }
        }
        out.push(p);
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot, &mut entry) }.is_ok();
    }
    // SAFETY: our own snapshot handle.
    let _ = unsafe { CloseHandle(snapshot) };
    out
}

static STOP: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn on_ctrl(_kind: u32) -> windows::core::BOOL {
    STOP.store(true, Ordering::Relaxed);
    true.into()
}

/// True once Ctrl+C or a window close asked the suite to end.
pub fn stop_asked() -> bool {
    STOP.load(Ordering::Relaxed)
}

pub fn watch_ctrl_c() {
    // SAFETY: the handler only sets a flag.
    let _ = unsafe { SetConsoleCtrlHandler(Some(on_ctrl), true) };
}
