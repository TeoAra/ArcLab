//! Title memory the B580 reads and writes where it is: a heap opened on memory the title
//! already has, and a buffer placed in it, so that the card works on the title's own bytes
//! with no copy in between, as the console's one memory does.
//!
//! Direct3D 12 opens such heaps two ways: `OpenExistingHeapFromAddress` takes a whole
//! `VirtualAlloc` allocation, and `OpenExistingHeapFromAddress1` (`ID3D12Device13`) takes any
//! committed part of an allocation or of a view of a section. ArcLab's title memory (`xmem`)
//! is views of pagefile-backed `SEC_RESERVE` sections, their pages committed through the
//! views, and private memory. The probe below measures what the B580's driver makes of both:
//! both open, in 0.2-2.2 ms for 1-4 MiB, and the card reads and writes the title's bytes; while
//! a heap stands the view under it cannot be unmapped (error 87).
//!
//! So title memory a command names by address (root views, vertex and index buffers, buffer
//! views) is opened in windows: the run of committed pages around the address with one
//! protection (`VirtualQuery`'s region), cut to 16 MiB boundaries and at most 256 MiB, as one
//! heap with one buffer placed over it. The card's address of a title address is that
//! buffer's plus the offset. Each window is opened once and kept.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12Device13,
    ID3D12GraphicsCommandList, ID3D12Heap, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READONLY, PAGE_READWRITE, VirtualQuery,
};
use windows::core::Interface;

use crate::adapter;

/// Title memory the card works on in place: `[start, end)`, and the card's address of `start`.
pub struct Window {
    pub start: u64,
    pub end: u64,
    /// The window ends where the title's memory region does: bindings that run past it are
    /// cut there.
    pub clipped: bool,
    pub buffer: ID3D12Resource,
    pub gpu: u64,
    heap: ID3D12Heap,
    /// A second buffer over the same heap, for copies within the window ([`copy`]).
    alias: OnceLock<Option<ID3D12Resource>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Window {}
// SAFETY: as above.
unsafe impl Sync for Window {}

impl Window {
    /// The card's address of the title's `address` (inside the window).
    pub fn gpu_address(&self, address: u64) -> u64 {
        self.gpu + (address - self.start)
    }

    /// A second buffer placed over the window's heap, made on first use. A copy from one part
    /// of the window to another needs two resources: one resource cannot be in a copy's
    /// source and destination states at once. Buffers keep their bytes across such aliases.
    fn alias(&self) -> Option<ID3D12Resource> {
        self.alias
            .get_or_init(|| {
                let card = adapter::host().ok()?;
                let mut made: Option<ID3D12Resource> = None;
                // SAFETY: a plain D3D12 call over the window's own heap.
                let placed = unsafe {
                    card.device.CreatePlacedResource(
                        &self.heap,
                        0,
                        &buffer_desc(self.end - self.start),
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut made,
                    )
                };
                placed.ok().and(made)
            })
            .clone()
    }
}

/// The buffer placed over a window's heap: all of it, read and written by shaders too.
fn buffer_desc(width: u64) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: width,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: Default::default(),
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    }
}

/// Copies the card was given in place, and their bytes.
static COPIES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Records on `list` a copy of `bytes` of title memory from `from` to `to`, made by the card
/// where both are, as the console's copies work on its one memory. The buffers stay in the
/// common state between commands: the copy promotes them, and a barrier right after it takes
/// them back, which also has the work after it wait for the copy's writes.
pub fn copy(list: &ID3D12GraphicsCommandList, to: u64, from: u64, bytes: u64) -> Result<(), &'static str> {
    if bytes == 0 {
        return Ok(());
    }
    let (Some(dst), Some(src)) = (window(to, bytes), window(from, bytes)) else {
        return Err("a copy of title memory the card cannot take in place");
    };
    if to + bytes > dst.end || from + bytes > src.end {
        return Err("a copy that runs past its memory window");
    }
    let within = Arc::ptr_eq(&dst, &src);
    let target = if within {
        dst.alias()
            .ok_or("no second buffer over a window copied within")?
    } else {
        dst.buffer.clone()
    };
    // SAFETY: plain D3D12 calls on the open list, with both ranges inside their buffers.
    unsafe {
        list.CopyBufferRegion(&target, to - dst.start, &src.buffer, from - src.start, bytes);
        list.ResourceBarrier(&[
            crate::texture::transition(
                &target,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COMMON,
            ),
            crate::texture::transition(
                &src.buffer,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            ),
        ]);
    }
    let n = COPIES[0].fetch_add(1, Ordering::Relaxed) + 1;
    let total = COPIES[1].fetch_add(bytes, Ordering::Relaxed) + bytes;
    if n <= 8 || n.is_power_of_two() {
        tracing::info!(
            n,
            to = format_args!("{to:#x}"),
            from = format_args!("{from:#x}"),
            bytes,
            within_one_window = within,
            total_bytes = total,
            "title memory copied by the card in place"
        );
    }
    Ok(())
}

static WINDOWS: LazyLock<Mutex<BTreeMap<u64, Arc<Window>>>> = LazyLock::new(Default::default);

const STEP: u64 = 16 << 20;
const MOST: u64 = 256 << 20;
const KIB_64: u64 = 64 << 10;

/// Windows opened, bytes they cover, and refusals.
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The window that holds `[address, address + len)` of title memory, opened on first use;
/// `None` for memory the card cannot take in place (not committed, of another protection,
/// refused by the driver), each reason once in the log.
pub fn window(address: u64, len: u64) -> Option<Arc<Window>> {
    if address == 0 {
        return None;
    }
    let len = len.max(1);
    let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(w) = windows
        .range(..=address)
        .rev()
        .take(8)
        .find(|(_, w)| address < w.end && (address + len <= w.end || w.clipped))
        .map(|(_, w)| w.clone())
    {
        return Some(w);
    }
    let made = open(address, len);
    if let Some(w) = &made
        && let Some(narrower) = windows.insert(w.start, w.clone())
    {
        // A wider window at the same start takes its place for new bindings, and it stays
        // open: lists recorded with its card addresses (root views, buffer views, vertex
        // streams) may run long after, and nothing else holds it. Let go, it was a heap and a
        // buffer freed under the card's work (DRED, run scene12: a page fault on a heap and a
        // resource freed lately, half a second into the first scene).
        let n = REPLACED.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            tracing::info!(
                n,
                start = format_args!("{:#x}", w.start),
                narrower_mib = (narrower.end - narrower.start) >> 20,
                mib = (w.end - w.start) >> 20,
                "a window widened at its start; the narrower one stays open"
            );
        }
        KEPT_OPEN.lock().unwrap_or_else(|e| e.into_inner()).push(narrower);
    }
    made
}

/// Windows a wider one replaced, kept open for the process's life ([`window`]).
static KEPT_OPEN: Mutex<Vec<Arc<Window>>> = Mutex::new(Vec::new());
static REPLACED: AtomicU64 = AtomicU64::new(0);

/// Memory about to go back to its allocator (a committed resource of the title's released):
/// if a window the card works through lies over it, the log says so, with the window. Its
/// allocator may give the pages back to Windows while the card's heap stands over them.
pub fn note_freed(address: u64, len: u64) {
    static TIMES: AtomicU64 = AtomicU64::new(0);
    let windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(w) = windows
        .range(..address + len.max(1))
        .rev()
        .find(|(_, w)| w.end > address)
        .map(|(_, w)| w.clone())
    else {
        return;
    };
    drop(windows);
    let n = TIMES.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 16 || n.is_power_of_two() {
        tracing::warn!(
            n,
            address = format_args!("{address:#x}"),
            len,
            window_start = format_args!("{:#x}", w.start),
            window_end = format_args!("{:#x}", w.end),
            "title memory under a card window goes back to its allocator"
        );
    }
}

/// The card's address of the title's `address`, for `len` bytes from it.
pub fn gpu_address(address: u64, len: u64) -> Option<u64> {
    window(address, len).map(|w| w.gpu_address(address))
}

fn refuse(why: &str, address: u64) -> Option<Arc<Window>> {
    let n = COUNTS[2].fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        tracing::warn!(
            n,
            address = format_args!("{address:#x}"),
            why,
            "title memory the card cannot take in place"
        );
    }
    None
}

/// The run of committed pages of one protection from `at` on (`VirtualQuery` answers from the
/// page asked for, not from the start of the run), and the allocation it is in.
fn run_from(at: u64) -> Option<(MEMORY_BASIC_INFORMATION, u64)> {
    let mut info = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: a query of this process's memory into our own structure.
    let got = unsafe { VirtualQuery(Some(at as *const _), &mut info, size_of_val(&info)) };
    (got != 0).then(|| (info, info.BaseAddress as u64 + info.RegionSize as u64))
}

fn open(address: u64, len: u64) -> Option<Arc<Window>> {
    let Some((info, run_end)) = run_from(address) else {
        return refuse("no memory there", address);
    };
    if info.State != MEM_COMMIT {
        return refuse("memory not committed", address);
    }
    if info.Protect != PAGE_READWRITE && info.Protect != PAGE_READONLY {
        return refuse("memory of another protection", address);
    }
    // The card places buffers on 64 KiB: a window starts on 64 KiB of the same allocation, as
    // far back as 16 MiB boundaries allow, where the pages from there on are like the
    // address's all the way to it.
    let allocation = info.AllocationBase as u64;
    let alike = |from: u64| {
        run_from(from).is_some_and(|(i, end)| {
            i.State == MEM_COMMIT
                && i.Protect == info.Protect
                && i.AllocationBase == info.AllocationBase
                && end > address
        })
    };
    let near = address / KIB_64 * KIB_64;
    let far = (address / STEP * STEP).max(allocation.next_multiple_of(KIB_64));
    let start = if far <= near && alike(far) {
        far
    } else if near >= allocation && alike(near) {
        near
    } else {
        return refuse("memory whose 64 KiB around it differs", address);
    };
    let Some((_, region_end)) = run_from(start) else {
        return refuse("no memory there", address);
    };
    let region = (start, region_end.max(run_end));
    let wanted_end = (address + len).min(region.1);
    let mut end = wanted_end.next_multiple_of(STEP).min(region.1);
    if end - start > MOST {
        end = (start + MOST).max(wanted_end).min(region.1);
    }
    // Whole 64 KiB blocks: a buffer takes its width in them.
    let end = start + ((end - start) / KIB_64 * KIB_64).max(KIB_64.min(region.1 - start) / KIB_64 * KIB_64);
    if end <= address {
        return refuse("memory that ends within 64 KiB of its start", address);
    }
    let card = adapter::host().ok()?;
    let Ok(device) = card.device.cast::<ID3D12Device13>() else {
        return refuse("the card's runtime has no ID3D12Device13", address);
    };
    let started = Instant::now();
    // SAFETY: committed memory of this process, as the query found it.
    let heap: ID3D12Heap =
        match unsafe { device.OpenExistingHeapFromAddress1(start as *const _, (end - start) as usize) } {
            Ok(h) => h,
            Err(e) => {
                tracing::debug!(error = %e, start, end, "a window the driver refused");
                return refuse("the driver did not open it", address);
            }
        };
    let desc = buffer_desc(end - start);
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: a plain D3D12 call over the heap just opened.
    let placed = unsafe {
        card.device
            .CreatePlacedResource(&heap, 0, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer)
    };
    let Some(buffer) = placed.as_ref().ok().and(buffer) else {
        static TOLD: AtomicU64 = AtomicU64::new(0);
        if TOLD.fetch_add(1, Ordering::Relaxed) < 6 {
            tracing::warn!(
                error = ?placed.err(),
                start = format_args!("{start:#x}"),
                end = format_args!("{end:#x}"),
                region_start = format_args!("{:#x}", region.0),
                region_end = format_args!("{:#x}", region.1),
                protect = info.Protect.0,
                kind = info.Type.0,
                messages = %adapter::messages(),
                "the card placed no buffer over opened title memory"
            );
        }
        return refuse("no buffer placed over it", address);
    };
    // Named for DRED, which names what a page fault hit.
    let name = format!("title memory window {start:#x}..{end:#x}");
    adapter::name(&heap, &name);
    adapter::name(&buffer, &name);
    // SAFETY: a plain D3D12 call.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let n = COUNTS[0].fetch_add(1, Ordering::Relaxed) + 1;
    let total = COUNTS[1].fetch_add(end - start, Ordering::Relaxed) + (end - start);
    if n <= 16 || n.is_power_of_two() {
        tracing::info!(
            n,
            start = format_args!("{start:#x}"),
            mib = (end - start) >> 20,
            total_mib = total >> 20,
            micros = started.elapsed().as_micros() as u64,
            "title memory opened for the card in place"
        );
    }
    Some(Arc::new(Window {
        start,
        end,
        clipped: end == region.1 || end < address + len,
        buffer,
        gpu,
        heap,
        alias: OnceLock::new(),
    }))
}

/// The memory regions of `[address, address + len)` as `VirtualQuery` gives them (at most
/// `most`): base, size, state, protection, type, allocation base. For measuring why a range is
/// not one window.
pub fn regions(address: u64, len: u64, most: usize) -> String {
    let mut out = String::new();
    let mut at = address;
    for _ in 0..most {
        if at >= address + len {
            break;
        }
        let Some((i, end)) = run_from(at) else { break };
        out.push_str(&format!(
            "[{:#x} +{:#x} state {:#x} protect {:#x} type {:#x} allocation {:#x}] ",
            i.BaseAddress as u64, i.RegionSize, i.State.0, i.Protect.0, i.Type.0, i.AllocationBase as u64
        ));
        at = end;
    }
    out
}

/// Windows opened, the bytes they cover, and refusals so far.
pub fn counts() -> (u64, u64, u64) {
    (
        COUNTS[0].load(Ordering::Relaxed),
        COUNTS[1].load(Ordering::Relaxed),
        COUNTS[2].load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;
    use std::time::Instant;

    use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_FENCE_FLAG_NONE,
        D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD,
        D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER,
        D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_FLAGS, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ID3D12CommandAllocator, ID3D12CommandQueue, ID3D12Device, ID3D12Device3, ID3D12Device13, ID3D12Fence,
        ID3D12GraphicsCommandList, ID3D12Heap, ID3D12Resource,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    use windows::Win32::System::Memory::{
        CreateFileMappingW, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3,
        PAGE_READWRITE, SEC_RESERVE, UNMAP_VIEW_OF_FILE_FLAGS, UnmapViewOfFile2, VIRTUAL_ALLOCATION_TYPE,
        VirtualAlloc, VirtualFree,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;
    use windows::core::Interface;

    use crate::adapter;

    const SIZE: usize = 4 << 20;

    fn buffer(size: usize, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: size as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: Default::default(),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
        }
    }

    fn committed(
        device: &ID3D12Device,
        kind: windows::Win32::Graphics::Direct3D12::D3D12_HEAP_TYPE,
        size: usize,
    ) -> ID3D12Resource {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: kind,
            ..Default::default()
        };
        let state = if kind == D3D12_HEAP_TYPE_UPLOAD {
            D3D12_RESOURCE_STATE_GENERIC_READ
        } else {
            D3D12_RESOURCE_STATE_COPY_DEST
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain D3D12 calls with valid descriptions.
        unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &buffer(size, D3D12_RESOURCE_FLAG_NONE),
                    state,
                    None,
                    &mut made,
                )
                .unwrap();
        }
        made.unwrap()
    }

    /// Runs `record` on a direct queue of the card and waits for it.
    fn run(device: &ID3D12Device, record: impl FnOnce(&ID3D12GraphicsCommandList)) {
        // SAFETY: plain D3D12 calls; the list is closed before it runs and waited for.
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let allocator: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                .unwrap();
            record(&list);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            // (a null event: the call returns once the value is reached)
            fence
                .SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default())
                .unwrap();
            assert!(device.GetDeviceRemovedReason().is_ok(), "the card was removed");
        }
    }

    fn pattern(at: usize) -> u8 {
        (at.wrapping_mul(2_654_435_761) >> 13) as u8
    }

    /// Opens `[at, at + size)` as a heap and places a buffer over it; the card copies the
    /// first half out and writes the second half from an upload buffer. Returns what went
    /// right, as text, and fails the test on wrong bytes.
    ///
    /// # Safety
    /// `at` is committed read-write memory of `size` bytes this test owns.
    unsafe fn round_trip(device: &ID3D12Device, heap: &ID3D12Heap, at: *mut u8, size: usize) -> String {
        // SAFETY: the caller's memory.
        let memory = unsafe { std::slice::from_raw_parts_mut(at, size) };
        for (i, b) in memory.iter_mut().enumerate() {
            *b = pattern(i);
        }
        let mut placed: Option<ID3D12Resource> = None;
        // SAFETY: a plain D3D12 call.
        let made = unsafe {
            device.CreatePlacedResource(
                heap,
                0,
                &buffer(size, D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER),
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut placed,
            )
        };
        let Some(placed) = made.as_ref().ok().and(placed) else {
            return format!("no buffer placed in the heap: {made:?}");
        };
        let half = size / 2;
        let readback = committed(device, D3D12_HEAP_TYPE_READBACK, half);
        let upload = committed(device, D3D12_HEAP_TYPE_UPLOAD, half);
        // SAFETY: an upload buffer of `half` bytes, mapped while it is written.
        unsafe {
            let mut p: *mut c_void = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut p)).unwrap();
            for i in 0..half {
                *p.cast::<u8>().add(i) = !pattern(i);
            }
            upload.Unmap(0, None);
        }
        let started = Instant::now();
        run(device, |list| {
            // SAFETY: plain copies between live buffers (buffers decay from COMMON for copies).
            unsafe {
                list.CopyBufferRegion(&readback, 0, &placed, 0, half as u64);
                list.CopyBufferRegion(&placed, half as u64, &upload, 0, half as u64);
            }
        });
        let took = started.elapsed();
        // SAFETY: the readback buffer after the card is done.
        let read = unsafe {
            let mut p: *mut c_void = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut p)).unwrap();
            let v = std::slice::from_raw_parts(p.cast::<u8>(), half).to_vec();
            readback.Unmap(0, None);
            v
        };
        let read_ok = read.iter().enumerate().all(|(i, &b)| b == pattern(i));
        let written_ok = memory[half..].iter().enumerate().all(|(i, &b)| b == !pattern(i));
        assert!(read_ok, "the card read other bytes than the title memory holds");
        assert!(written_ok, "the card's writes did not land in the title memory");
        format!("the card read {half} bytes in place and wrote {half} back ({took:?} for both)")
    }

    /// Measures whether the B580 reads and writes title memory in place, made as `xmem`
    /// makes it, and what opening costs.
    #[test]
    #[ignore = "a probe of the target machine's card: cargo test -p arclab-gpu inplace -- --ignored --nocapture"]
    fn the_card_reads_and_writes_title_memory_in_place() {
        let card = adapter::host().expect("a card");
        let device = &card.device;
        println!("card: {}", card.name);
        let process = unsafe { GetCurrentProcess() };

        // A view of a SEC_RESERVE section, its pages committed through the view (xmem's way).
        // SAFETY: plain memory calls on objects this test owns.
        unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE | SEC_RESERVE,
                0,
                SIZE as u32,
                None,
            )
            .unwrap();
            let view = MapViewOfFile3(
                section,
                Some(process),
                None,
                0,
                SIZE,
                VIRTUAL_ALLOCATION_TYPE(0),
                PAGE_READWRITE.0,
                None,
            );
            assert!(!view.Value.is_null(), "no view");
            let at = VirtualAlloc(Some(view.Value), SIZE, MEM_COMMIT, PAGE_READWRITE);
            assert!(!at.is_null(), "no commit through the view");

            match device.cast::<ID3D12Device13>() {
                Err(e) => println!("ID3D12Device13: not offered ({e})"),
                Ok(d13) => {
                    let started = Instant::now();
                    let opened: windows::core::Result<ID3D12Heap> =
                        d13.OpenExistingHeapFromAddress1(view.Value, SIZE);
                    println!(
                        "section view, whole ({} MiB): open {:?} in {:?}",
                        SIZE >> 20,
                        opened.as_ref().map(|_| ()),
                        started.elapsed()
                    );
                    if let Ok(heap) = &opened {
                        println!("  {}", round_trip(device, heap, view.Value.cast(), SIZE));
                        let unmapped = UnmapViewOfFile2(process, view, UNMAP_VIEW_OF_FILE_FLAGS(0));
                        println!("  unmapping the view while the heap stands: {unmapped:?}");
                        if unmapped.is_ok() {
                            // (mapped again for the parts below)
                            let again = MapViewOfFile3(
                                section,
                                Some(process),
                                Some(view.Value),
                                0,
                                SIZE,
                                VIRTUAL_ALLOCATION_TYPE(0),
                                PAGE_READWRITE.0,
                                None,
                            );
                            println!(
                                "  mapped again at the same address: {}",
                                again.Value == view.Value
                            );
                        }
                    }
                    drop(opened);
                    // A part of the view: 1 MiB from 64 KiB on.
                    let part = view.Value.cast::<u8>().add(64 << 10);
                    let started = Instant::now();
                    let opened: windows::core::Result<ID3D12Heap> =
                        d13.OpenExistingHeapFromAddress1(part.cast(), 1 << 20);
                    println!(
                        "section view, a 1 MiB part: open {:?} in {:?}",
                        opened.as_ref().map(|_| ()),
                        started.elapsed()
                    );
                    if let Ok(heap) = &opened {
                        println!("  {}", round_trip(device, heap, part, 1 << 20));
                    }
                }
            }
            let _ = UnmapViewOfFile2(
                process,
                MEMORY_MAPPED_VIEW_ADDRESS { Value: view.Value },
                UNMAP_VIEW_OF_FILE_FLAGS(0),
            );
            let _ = CloseHandle(section);

            // Private memory, a whole allocation.
            let private = VirtualAlloc(None, SIZE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
            assert!(!private.is_null());
            let started = Instant::now();
            let opened: windows::core::Result<ID3D12Heap> = device
                .cast::<ID3D12Device3>()
                .unwrap()
                .OpenExistingHeapFromAddress(private);
            println!(
                "private memory, whole ({} MiB): open {:?} in {:?}",
                SIZE >> 20,
                opened.as_ref().map(|_| ()),
                started.elapsed()
            );
            if let Ok(heap) = &opened {
                println!("  {}", round_trip(device, heap, private.cast(), SIZE));
            }
            drop(opened);
            let _ = VirtualFree(private, 0, MEM_RELEASE);
        }
    }

    /// [`super::copy`] on the card: within one window (through its second buffer) and between
    /// two windows, the bytes arrive and nothing around them or at the source changes.
    #[test]
    #[ignore = "needs the target machine's card: cargo test -p arclab-gpu copies -- --ignored"]
    fn the_card_copies_title_memory_in_place() {
        const LEN: usize = 2 << 20;
        const PART: usize = 64 << 10;
        const WITHIN: usize = 1 << 20;
        const BETWEEN: usize = 4096;
        let card = adapter::host().expect("a card");
        // Two allocations of the title's kind. They stay to the end of the process: windows,
        // once open, stay open on them.
        // SAFETY: memory this test owns.
        let (a, b) = unsafe {
            let a = VirtualAlloc(None, LEN, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE).cast::<u8>();
            let b = VirtualAlloc(None, LEN, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE).cast::<u8>();
            assert!(!a.is_null() && !b.is_null(), "no memory");
            for i in 0..PART {
                *a.add(i) = pattern(i);
            }
            (a, b)
        };
        run(&card.device, |list| {
            super::copy(list, a as u64 + WITHIN as u64, a as u64, PART as u64)
                .expect("a copy within one window");
            super::copy(list, b as u64 + BETWEEN as u64, a as u64, PART as u64)
                .expect("a copy between windows");
        });
        // SAFETY: the card is done with both allocations.
        let (a, b) = unsafe {
            (
                std::slice::from_raw_parts(a, LEN),
                std::slice::from_raw_parts(b, LEN),
            )
        };
        for i in 0..PART {
            assert_eq!(a[WITHIN + i], pattern(i), "within one window, byte {i}");
            assert_eq!(b[BETWEEN + i], pattern(i), "between windows, byte {i}");
            assert_eq!(a[i], pattern(i), "the source, byte {i}");
        }
        assert!(
            a[PART..WITHIN].iter().all(|&x| x == 0),
            "bytes before the copy within changed"
        );
        assert!(
            a[WITHIN + PART..].iter().all(|&x| x == 0),
            "bytes after the copy within changed"
        );
        assert!(
            b[..BETWEEN].iter().all(|&x| x == 0),
            "bytes before the copy between changed"
        );
        assert!(
            b[BETWEEN + PART..].iter().all(|&x| x == 0),
            "bytes after the copy between changed"
        );
    }
}
