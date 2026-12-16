//! The little of Direct3D 12 the trial needs: buffers on one card, copies
//! between them, and waiting until the card has run a copy.

use windows::core::Interface;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};

fn text<E: std::fmt::Display>(what: &'static str) -> impl Fn(E) -> String {
    move |e| format!("{what}: {e}")
}

pub struct Gpu {
    pub name: String,
    device: ID3D12Device,
    adapter: IDXGIAdapter3,
}

impl Gpu {
    /// The card whose name contains `prefer` (case ignored), else the one
    /// with the most memory of its own.
    pub fn open(prefer: &str) -> Result<Gpu, String> {
        let prefer = prefer.to_lowercase();
        // SAFETY: plain DXGI and D3D12 calls on objects created here.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(text("CreateDXGIFactory1"))?;
            let mut best: Option<(u64, IDXGIAdapter1, String)> = None;
            let mut index = 0;
            while let Ok(adapter) = factory.EnumAdapters1(index) {
                index += 1;
                let Ok(desc) = adapter.GetDesc1() else { continue };
                let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..end]);
                if desc.DedicatedVideoMemory == 0 || name.contains("Basic Render") {
                    continue;
                }
                let wanted = !prefer.is_empty() && name.to_lowercase().contains(&prefer);
                let score = (u64::from(wanted) << 62) | (desc.DedicatedVideoMemory as u64 >> 2);
                if best.as_ref().is_none_or(|b| score > b.0) {
                    best = Some((score, adapter, name));
                }
            }
            let (_, adapter, name) = best.ok_or("no graphics card with memory of its own")?;
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(text("D3D12CreateDevice"))?;
            Ok(Gpu {
                name,
                device: device.ok_or("D3D12CreateDevice gave no device")?,
                adapter: adapter.cast().map_err(text("IDXGIAdapter3"))?,
            })
        }
    }

    /// (budget, in use) of the card's own memory for this process, in bytes.
    pub fn memory(&self) -> (u64, u64) {
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: writes the structure given.
        let _ = unsafe { self.adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) };
        (info.Budget, info.CurrentUsage)
    }

    /// A buffer of `bytes`: in the card's memory, or (`upload`) in the PC's
    /// memory where the processor can write it.
    pub fn buffer(&self, bytes: u64, upload: bool) -> Result<ID3D12Resource, String> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: if upload { D3D12_HEAP_TYPE_UPLOAD } else { D3D12_HEAP_TYPE_DEFAULT },
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let state = if upload { D3D12_RESOURCE_STATE_GENERIC_READ } else { D3D12_RESOURCE_STATE_COMMON };
        let mut out: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptions; the result is written to `out`.
        unsafe { self.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out) }
            .map_err(text("CreateCommittedResource"))?;
        out.ok_or_else(|| "CreateCommittedResource gave no buffer".to_owned())
    }

    /// An upload buffer of `bytes` filled with a pattern, and where its
    /// bytes are (mapped for as long as the buffer lives).
    pub fn source(&self, bytes: u64) -> Result<(ID3D12Resource, *mut u8), String> {
        let buffer = self.buffer(bytes, true)?;
        let mut data = std::ptr::null_mut();
        // SAFETY: a CPU-visible buffer of our own, mapped whole.
        unsafe { buffer.Map(0, None, Some(&mut data)) }.map_err(text("Map"))?;
        let data: *mut u8 = data.cast();
        // SAFETY: the mapping is `bytes` long.
        let slice = unsafe { std::slice::from_raw_parts_mut(data, bytes as usize) };
        for (i, word) in slice.chunks_exact_mut(8).enumerate() {
            word.copy_from_slice(&(i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15).to_le_bytes());
        }
        Ok((buffer, data))
    }
}

/// One thread's way to run copies on the card and wait for them.
pub struct Runner {
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    event: HANDLE,
    value: u64,
}

impl Runner {
    pub fn new(gpu: &Gpu) -> Result<Runner, String> {
        // SAFETY: plain object creation on our device.
        unsafe {
            let queue: ID3D12CommandQueue = gpu
                .device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .map_err(text("CreateCommandQueue"))?;
            let allocator: ID3D12CommandAllocator =
                gpu.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(text("CreateCommandAllocator"))?;
            let list: ID3D12GraphicsCommandList =
                gpu.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(text("CreateCommandList"))?;
            list.Close().map_err(text("Close"))?;
            let fence: ID3D12Fence = gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(text("CreateFence"))?;
            let event = CreateEventW(None, false, false, None).map_err(text("CreateEventW"))?;
            Ok(Runner { queue, allocator, list, fence, event, value: 0 })
        }
    }

    /// Copies the first `bytes` of `from` to `to` and returns once the card
    /// has done it.
    pub fn copy(&mut self, to: &ID3D12Resource, from: &ID3D12Resource, bytes: u64) -> Result<(), String> {
        // SAFETY: the list's last run was waited for (every copy waits);
        // both buffers are alive and at least `bytes` long.
        unsafe {
            self.allocator.Reset().map_err(text("allocator Reset"))?;
            self.list.Reset(&self.allocator, None).map_err(text("list Reset"))?;
            self.list.CopyBufferRegion(to, 0, from, 0, bytes);
            self.list.Close().map_err(text("Close"))?;
            let list: ID3D12CommandList = self.list.cast().map_err(text("ID3D12CommandList"))?;
            self.queue.ExecuteCommandLists(&[Some(list)]);
        }
        self.wait()
    }

    /// Returns once everything sent on this queue so far has run.
    pub fn wait(&mut self) -> Result<(), String> {
        self.value += 1;
        // SAFETY: our fence and our event, waited for by this thread only.
        unsafe {
            self.queue.Signal(&self.fence, self.value).map_err(text("Signal"))?;
            if self.fence.GetCompletedValue() < self.value {
                self.fence.SetEventOnCompletion(self.value, self.event).map_err(text("SetEventOnCompletion"))?;
                WaitForSingleObject(self.event, INFINITE);
            }
            if self.fence.GetCompletedValue() == u64::MAX {
                return Err("the graphics device was lost".into());
            }
        }
        Ok(())
    }
}
