//! Command lists: the title's calls record straight into a B580 command list.
//!
//! The console's command lists are written by the title's own inlined code as long as the
//! command buffer has room: it reads the put pointer and the limits right after the list's
//! type, and only when a command does not fit does it call the list's method through the
//! table. ArcLab's lists have that layout with every limit at zero, so no inline write ever
//! fits and every command comes to ArcLab's methods (the VIctory projects' notes give the
//! layout, the methods' slots and the console's interface ids). Each method records into the
//! B580 command list behind the title's list at once: no second recording to replay later,
//! so the processor's cost per command stays low on a low-end PC.
//!
//! A list keeps the state the title sets for its draws (pipeline, root signatures and
//! arguments, descriptor heaps, vertex and index buffers); each draw or dispatch then brings
//! the B580 list up to date: the B580 pipeline and its root signature (`pipeline.rs`), the user
//! data the translated shaders read, root views and buffers as the title's memory in place
//! (`inplace.rs`), the descriptors the tables name (`mirror.rs`), and the states of the
//! textures involved (`texture.rs`). State the B580 keeps across draws (viewports, scissors,
//! blend factor, stencil reference, topology, targets) is set as the title sets it.
//!
//! A title list records from a title allocator, as on PC, so its B580 list records from the
//! B580 allocator behind it (`allocator.rs`).

use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};

use arclab_shader::RootType;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_CLEAR_FLAGS, D3D12_COMMAND_LIST_TYPE, D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_INDEX_BUFFER_VIEW, D3D12_RESOURCE_BARRIER,
    D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_UAV,
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_UAV_BARRIER, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_VERTEX_BUFFER_VIEW, D3D12_VIEWPORT,
    ID3D12CommandList, ID3D12DeviceChild, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList1,
    ID3D12GraphicsCommandList2, ID3D12GraphicsCommandList3, ID3D12GraphicsCommandList4, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use crate::object::{
    self, BASE_IIDS, E_FAIL, E_INVALIDARG, HRESULT, Iid, LIST, Object, S_OK, Table, This, guid, iid_of,
    missing_table,
};
use crate::pipeline::{ROOT_SRV, ROOT_UAV};
use crate::texture::{HostTexture, States};
use crate::{adapter, allocator, descriptor, device, inplace, mirror, pipeline};

/// The list interfaces the title may ask for: the PC's up to `ID3D12GraphicsCommandList4`,
/// whose ids the console shares, then the console's own `ID3D12GraphicsCommandList5` and
/// `6` (the title asks for 6; the VIctory projects' notes).
const LIST_IIDS: [Iid; 8] = [
    iid_of(ID3D12CommandList::IID),
    iid_of(ID3D12GraphicsCommandList::IID),
    iid_of(ID3D12GraphicsCommandList1::IID),
    iid_of(ID3D12GraphicsCommandList2::IID),
    iid_of(ID3D12GraphicsCommandList3::IID),
    iid_of(ID3D12GraphicsCommandList4::IID),
    guid(
        0x55050859,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    guid(
        0xc3827890,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
];

fn answers(iid: &Iid) -> bool {
    LIST_IIDS.contains(iid) || BASE_IIDS.contains(iid) || *iid == iid_of(ID3D12DeviceChild::IID)
}

/// A console command list.
#[repr(C)]
pub struct List {
    object: Object,
    /// The list's type; the title reads it here.
    kind: u32,
    /// The command buffer's put pointer, then its plain, draw, API and unbiased API limits:
    /// all zero, so no inline command fits.
    put: [u64; 5],
    reserved: [u32; 64],
    /// State the title's inlined code keeps while it builds commands.
    graphics_root_headers: [u32; 128],
    compute_root_headers: [u32; 128],
    pipeline_shadow: [u32; 8],
    /// More of the title's: its state flush writes a pipeline's 32 bytes at 0x544-0x564, so
    /// its layout runs past 0x560 by an amount not known; ArcLab's fields stay clear of it.
    title_more: [u32; 256],
    /// The B580 list the title's calls record into ([`HostList`]).
    pub(crate) host: HostList,
    /// The recording is new since the last submission (made, or reset since).
    fresh_recording: std::sync::atomic::AtomicBool,
    /// The B580 list the last submission took, and the memory of the dispatches it converted:
    /// run again if the title submits the list again without a reset; let go at the next reset.
    last_ran: Mutex<Option<(ID3D12GraphicsCommandList, Option<crate::threads::Scratch>)>>,
    /// What the recording asks of memory, since the last reset.
    recorded: Mutex<Recorded>,
    /// The title's draw state.
    draw: Mutex<Draw>,
    /// The B580 fence and value its last submission marks ([`List::wait_for_last_run`]).
    last_run: Mutex<Option<(ID3D12Fence, u64)>>,
    /// Memory handed out by [`allocate`] since the last reset.
    scratch: Mutex<Vec<Block>>,
    /// Textures the recording names directly (copies), kept alive until the card has run it:
    /// a texture retired meanwhile must not go while a list not yet submitted names it.
    named: Mutex<Vec<Arc<HostTexture>>>,
    /// Memory for the indirect dispatches counted in threads it converts (`threads.rs`).
    converted: Mutex<Option<crate::threads::Scratch>>,
}

/// The B580 list a title list records into. A submission of a new recording takes it, to run
/// while the title records the list again, and leaves a fresh closed one for the next reset
/// ([`List::take_for_run`]), as the VIctory projects do (their `detach`). The console runs a
/// list submitted again while the card still runs it from before; the PC's runtime refuses a
/// list object that is still running. Waiting for the earlier run on the title's thread held
/// that thread while the earlier submission waited for work the same thread submits later (run
/// scene16: the direct queue stood 24 s with the title's submitting thread in that wait, and
/// the title stopped itself).
pub(crate) struct HostList(std::cell::UnsafeCell<ID3D12GraphicsCommandList>);

// SAFETY: the list is replaced only in `List::take_for_run`, on the thread that submits the
// title's list, which nothing records into or resets meanwhile (a list is closed when it is
// submitted); everything else reads it.
unsafe impl Sync for HostList {}
// SAFETY: as above; D3D12 objects are free-threaded.
unsafe impl Send for HostList {}

impl std::ops::Deref for HostList {
    type Target = ID3D12GraphicsCommandList;
    fn deref(&self) -> &ID3D12GraphicsCommandList {
        // SAFETY: see the type's note.
        unsafe { &*self.0.get() }
    }
}

impl HostList {
    /// Puts `new` in place of the list; the list that was there.
    ///
    /// # Safety
    /// Nothing reads the list meanwhile (see the type's note).
    unsafe fn replace(&self, new: ID3D12GraphicsCommandList) -> ID3D12GraphicsCommandList {
        // SAFETY: the caller's promise.
        unsafe { std::mem::replace(&mut *self.0.get(), new) }
    }
}

/// B580 lists a submission took, closed, and the memory of the dispatches they converted: by
/// list type, with the point of the card's timeline after which they have run. Once the card
/// is past it, a list is a title list's fresh list for its next reset.
static IDLE: Mutex<std::collections::VecDeque<Idle>> = Mutex::new(std::collections::VecDeque::new());

struct Idle {
    kind: u32,
    list: ID3D12GraphicsCommandList,
    _converted: Option<crate::threads::Scratch>,
    done: crate::queue::Points,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Idle {}

/// A closed B580 list of type `kind` no submission still runs: one the card is done with, or
/// a new one.
fn fresh_closed(kind: u32) -> Option<ID3D12GraphicsCommandList> {
    {
        let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        // Oldest first: the card gets through them in about that order.
        if let Some(at) = idle
            .iter()
            .take(64)
            .position(|i| i.kind == kind && i.done.passed())
        {
            return idle.remove(at).map(|i| i.list);
        }
    }
    // Lists are made open from an allocator; one of ArcLab's per type, for lists closed at
    // once, which take nothing from it (a lock: an allocator records one list at a time).
    struct Spare(Vec<(u32, windows::Win32::Graphics::Direct3D12::ID3D12CommandAllocator)>);
    // SAFETY: D3D12 objects are free-threaded.
    unsafe impl Send for Spare {}
    static SPARE_ALLOCATORS: Mutex<Spare> = Mutex::new(Spare(Vec::new()));
    let card = adapter::host().ok()?;
    let mut spare = SPARE_ALLOCATORS.lock().unwrap_or_else(|e| e.into_inner());
    let allocator = match spare.0.iter().find(|(k, _)| *k == kind) {
        Some((_, a)) => a.clone(),
        None => {
            // SAFETY: a plain D3D12 call.
            let a = unsafe {
                card.device
                    .CreateCommandAllocator::<windows::Win32::Graphics::Direct3D12::ID3D12CommandAllocator>(
                        D3D12_COMMAND_LIST_TYPE(kind as i32),
                    )
            }
            .ok()?;
            spare.0.push((kind, a.clone()));
            a
        }
    };
    // SAFETY: plain D3D12 calls; the allocator records this one list, closed at once.
    unsafe {
        let list: ID3D12GraphicsCommandList = card
            .device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE(kind as i32), &allocator, None)
            .ok()?;
        list.Close().ok()?;
        static MADE: AtomicU64 = AtomicU64::new(0);
        let n = MADE.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 4 || n.is_power_of_two() {
            tracing::info!(n, kind, "a B580 list made for a title list's next recording");
        }
        Some(list)
    }
}

/// Memory of ArcLab's that the processor writes and the card reads at the same address, in
/// place, like the title's own (`inplace.rs`).
struct Block {
    at: usize,
    size: usize,
    used: usize,
}

// SAFETY: plain memory of ArcLab's, handed out by address.
unsafe impl Send for Block {}

impl Block {
    /// A new block of at least `size` bytes, in 64 KiB steps.
    fn new(size: usize) -> Option<Block> {
        use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let size = size.max(BLOCK).checked_next_multiple_of(64 << 10)?;
        // SAFETY: a plain allocation of committed memory.
        let at = unsafe { VirtualAlloc(None, size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) } as usize;
        (at != 0).then_some(Block { at, size, used: 0 })
    }

    /// `size` bytes at `align` in what is left, if they fit.
    fn take(&mut self, size: usize, align: usize) -> Option<usize> {
        let start = (self.at + self.used).checked_next_multiple_of(align)?;
        let end = start.checked_add(size)?;
        (end <= self.at + self.size).then(|| {
            self.used = end - self.at;
            start
        })
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        use windows::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
        crate::inplace::note_freed(self.at as u64, self.size as u64);
        // SAFETY: allocated by `Block::new`; nothing hands it out any more.
        let _ = unsafe { VirtualFree(self.at as *mut _, 0, MEM_RELEASE) };
    }
}

/// The smallest block.
const BLOCK: usize = 1 << 20;

/// Blocks of lists reset since, free once the card has run what was submitted until then.
static SPARE: Mutex<Vec<(crate::queue::Points, Vec<Block>)>> = Mutex::new(Vec::new());

/// A spare block of at least `size` bytes the card is done with, emptied.
fn spare(size: usize) -> Option<Block> {
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    for (done, blocks) in spare.iter_mut() {
        if !done.passed() {
            continue;
        }
        if let Some(i) = blocks.iter().position(|b| b.size >= size) {
            let mut b = blocks.swap_remove(i);
            b.used = 0;
            return Some(b);
        }
    }
    spare.retain(|(_, blocks)| !blocks.is_empty());
    None
}

/// The console's list method 0x4a0, `(size, alignment) -> pointer`: memory the list keeps until
/// it is reset, which the processor writes and the card reads at the same address; null when
/// there is none (the VIctory projects' notes). The title's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`) puts its instance descriptions there; without it the builder wrote
/// through `E_NOTIMPL` taken as a pointer, 110 s into the story's loading (measured).
extern "system" fn allocate(this: This, size: u64, alignment: u64) -> *mut u8 {
    let align = usize::try_from(alignment).unwrap_or(0).max(16);
    let Ok(size) = usize::try_from(size) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() || size > 1 << 30 {
        return std::ptr::null_mut();
    }
    let mut scratch = list(this).scratch.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(at) = scratch.last_mut().and_then(|b| b.take(size, align)) {
        return at as *mut u8;
    }
    let need = size + align;
    let Some(mut block) = spare(need).or_else(|| Block::new(need)) else {
        tracing::warn!(size, align, "no memory for a list's allocation (0x4a0)");
        return std::ptr::null_mut();
    };
    let at = block.take(size, align).unwrap_or(0);
    scratch.push(block);
    at as *mut u8
}

/// The PC's `ResourceBarrier(count, barriers)` (0xd0): ArcLab moves textures between states
/// itself, so what is left of the title's barriers is the order of the work around them.
extern "system" fn resource_barrier(this: This, _count: u32, _barriers: *const u8) {
    uav_barrier(this);
}
const _: () = assert!(std::mem::offset_of!(List, put) == 0x18);
const _: () = assert!(std::mem::offset_of!(List, pipeline_shadow) + 32 == 0x560);

/// A wait of a list for a value in memory: the GPU goes on once `value` at `address` compares
/// with the reference as asked (D3D12's comparison numbers: 1 never, 2 less, 3 equal, 4 less
/// or equal, 5 greater, 6 not equal, 7 greater or equal, 8 always).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryWait {
    pub address: u64,
    pub comparison: u32,
    pub reference: u64,
    pub wide: bool,
}

impl MemoryWait {
    /// Whether `value` (the memory's, 4 or 8 bytes) meets the wait.
    pub fn met_by(&self, value: u64) -> bool {
        let (v, r) = if self.wide {
            (value, self.reference)
        } else {
            (value & 0xffff_ffff, self.reference & 0xffff_ffff)
        };
        match self.comparison {
            1 => false,
            2 => v < r,
            3 => v == r,
            4 => v <= r,
            5 => v > r,
            6 => v != r,
            7 => v >= r,
            _ => true,
        }
    }

    /// Whether memory meets it now.
    pub fn met(&self) -> bool {
        // SAFETY: the title's own address, as its list named it.
        let value = unsafe {
            if self.wide {
                (self.address as *const u64).read_volatile()
            } else {
                u64::from((self.address as *const u32).read_volatile())
            }
        };
        self.met_by(value)
    }
}

/// What a recording asks of memory: values to write when the work before is done, and waits
/// for values.
#[derive(Debug, Default)]
pub struct Recorded {
    pub writes: Vec<crate::watch::Write>,
    pub waits: Vec<MemoryWait>,
}

/// `D3D12_VERTEX_BUFFER_VIEW`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VertexView {
    pub address: u64,
    pub size: u32,
    pub stride: u32,
}

/// `D3D12_INDEX_BUFFER_VIEW`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct IndexView {
    pub address: u64,
    pub size: u32,
    pub format: u32,
}

/// Root parameters a root signature has at most.
const PARAMETERS: usize = 64;

/// The title's root arguments of one kind of pipeline (graphics or compute), by root parameter.
struct Args {
    constants: Box<[[u32; PARAMETERS]; PARAMETERS]>,
    tables: [u64; PARAMETERS],
    views: [u64; PARAMETERS],
}

impl Default for Args {
    fn default() -> Self {
        Args {
            constants: Box::new([[0; PARAMETERS]; PARAMETERS]),
            tables: [0; PARAMETERS],
            views: [0; PARAMETERS],
        }
    }
}

/// What the title has set for its draws, and what the B580 list has bound.
#[derive(Default)]
struct Draw {
    pipeline: usize,
    /// The title's root signatures: graphics, compute.
    roots: [usize; 2],
    args: [Args; 2],
    /// The title's bound shader-visible heaps: views, samplers (start and records).
    title_heaps: [(u64, u32); 2],
    heaps_bound: bool,
    bound_pipeline: usize,
    bound_root: [usize; 2],
    /// The topology the title set since the reset (0: none), and the one the B580 list has.
    topology: u32,
    bound_topology: i32,
    vertex: [VertexView; 32],
    index: IndexView,
    /// The textures bound as targets, in their target states while bound.
    targets: Vec<Arc<HostTexture>>,
    textures: States,
    /// The threads along X a dispatch counted in threads runs (0: all of every group), for the
    /// programs that read it (`USER_DISPATCH_THREADS_X`).
    threads_x: u32,
}

// SAFETY: the raw addresses are the title's objects; the rest is D3D12 objects and plain data.
unsafe impl Send for Draw {}

fn list<'a>(this: This) -> &'a List {
    // SAFETY: called from list methods only, with a list.
    unsafe { &*this.cast::<List>() }
}

/// The list `this` is: the title passes its lists where lists go.
pub(crate) fn of<'a>(this: This) -> Option<&'a List> {
    // SAFETY: as above; null is no list.
    unsafe { this.cast::<List>().as_ref() }
}

impl List {
    /// What the recording asks of memory.
    pub(crate) fn recorded(&self) -> MutexGuard<'_, Recorded> {
        self.recorded.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn draw(&self) -> MutexGuard<'_, Draw> {
        self.draw.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits until the card has run this list's last submission. The console runs a list
    /// again while the card still runs it from before; the PC's runtime does not, and removes
    /// the device instead (measured after the first A press, debug layer: "the command queue
    /// fence has not advanced past previous executions of the command list", then
    /// `DXGI_ERROR_INVALID_CALL`). Each wait is counted, with its time, in the log.
    pub(crate) fn wait_for_last_run(&self) {
        static WAITS: AtomicU64 = AtomicU64::new(0);
        static WAITED_US: AtomicU64 = AtomicU64::new(0);
        let last = self.last_run.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some((fence, value)) = last else {
            return;
        };
        // SAFETY: plain D3D12 calls; a null event makes the call return when the fence gets
        // to the value (a removed device's fences answer at once).
        unsafe {
            if fence.GetCompletedValue() >= value {
                return;
            }
            let started = std::time::Instant::now();
            let _ = fence.SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default());
            let us = started.elapsed().as_micros() as u64;
            let n = WAITS.fetch_add(1, Ordering::Relaxed) + 1;
            let total = WAITED_US.fetch_add(us, Ordering::Relaxed) + us;
            if n <= 8 || n.is_power_of_two() {
                tracing::info!(
                    n,
                    micros = us,
                    total_ms = total / 1000,
                    "a list submitted again waited for the card to finish its last run"
                );
            }
        }
    }

    /// The B580 fence and value that mark this list's latest submission done.
    pub(crate) fn ran_until(&self, fence: &ID3D12Fence, value: u64) {
        *self.last_run.lock().unwrap_or_else(|e| e.into_inner()) = Some((fence.clone(), value));
    }

    /// The B580 list a submission runs for this list ([`HostList`]). A new recording's list is
    /// taken, with the memory of the dispatches it converted, and a fresh closed list left for
    /// the next reset: the title's thread never waits for an earlier run. A list submitted again
    /// without a reset runs its last list again, once the card has run it from before (logged:
    /// that wait is on the title's thread).
    pub(crate) fn take_for_run(&self) -> ID3D12GraphicsCommandList {
        if self.fresh_recording.swap(false, Ordering::AcqRel) {
            if let Some(fresh) = fresh_closed(self.kind) {
                // SAFETY: the title's list is closed and submitted: nothing records into it.
                let ran = unsafe { self.host.replace(fresh) };
                let converted = self.converted.lock().unwrap_or_else(|e| e.into_inner()).take();
                let before = self
                    .last_ran
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .replace((ran.clone(), converted));
                // A recording submitted with no reset since the one before it went: the earlier
                // list's run is what `last_run` marks still.
                if let Some((list, converted)) = before {
                    self.retire(list, converted);
                }
                return ran;
            }
            // No fresh list: this list object runs again, after its earlier run.
            self.wait_for_last_run();
            return (*self.host).clone();
        }
        static AGAIN: AtomicU64 = AtomicU64::new(0);
        let n = AGAIN.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            tracing::info!(n, "a list submitted again without a reset");
        }
        self.wait_for_last_run();
        match &*self.last_ran.lock().unwrap_or_else(|e| e.into_inner()) {
            Some((list, _)) => list.clone(),
            None => (*self.host).clone(),
        }
    }

    /// Hands `list` (with the memory of the dispatches it converted) to the idle lists, to be
    /// a fresh list once the card is past this list's last run.
    fn retire(&self, list: ID3D12GraphicsCommandList, converted: Option<crate::threads::Scratch>) {
        let last = self.last_run.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let done = match last {
            Some((fence, value)) => crate::queue::Points::at(&fence, value),
            None => crate::queue::submitted(),
        };
        IDLE.lock().unwrap_or_else(|e| e.into_inner()).push_back(Idle {
            kind: self.kind,
            list,
            _converted: converted,
            done,
        });
    }
}

/// The console's list description for `CreateCommandListX`: type, flags, nodes and the size
/// of barrier batches (the VIctory projects' notes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ListDesc {
    pub kind: u32,
    pub flags: u32,
    pub nodes: u32,
    pub barrier_batch: u32,
}

/// Device method `CreateCommandList(nodes, kind, allocator, pipeline, iid, out)`.
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn create(
    _device: This,
    _nodes: u32,
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    make(kind, allocator, pipeline, iid, out)
}

/// The console's device method `CreateCommandListX(desc, allocator, pipeline, iid, out)`.
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn create_x(
    _device: This,
    desc: *const ListDesc,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title's description (null is refused).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "console command list");
    make(desc.kind, allocator, pipeline, iid, out)
}

/// A new list of type `kind`, open, recording from `allocator`, with `pipeline` set.
fn make(kind: u32, allocator: This, pipeline: This, iid: *const Iid, out: *mut This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    let Ok(card) = adapter::host() else {
        return E_FAIL;
    };
    let from = allocator::of(allocator);
    // SAFETY: a plain D3D12 call; lists start open, as the title's do.
    let host = match unsafe {
        card.device.CreateCommandList::<_, _, ID3D12GraphicsCommandList>(
            0,
            D3D12_COMMAND_LIST_TYPE(kind as i32),
            &from.host,
            None,
        )
    } {
        Ok(l) => l,
        Err(e) => {
            tracing::error!(kind, error = %e, "the B580 made no command list for the title's");
            return e.code().0;
        }
    };
    let list = Box::new(List {
        object: Object::new(&FUNCTIONS),
        kind,
        put: [0; 5],
        reserved: [0; 64],
        graphics_root_headers: [0; 128],
        compute_root_headers: [0; 128],
        pipeline_shadow: [0; 8],
        title_more: [0; 256],
        host: HostList(std::cell::UnsafeCell::new(host)),
        fresh_recording: std::sync::atomic::AtomicBool::new(true),
        last_ran: Mutex::new(None),
        recorded: Mutex::new(Recorded::default()),
        draw: Mutex::new(Draw {
            pipeline: pipeline as usize,
            ..Default::default()
        }),
        last_run: Mutex::new(None),
        scratch: Mutex::new(Vec::new()),
        named: Mutex::new(Vec::new()),
        converted: Mutex::new(None),
    });
    object::hand_out(LIST, list, iid, out, answers)
}

extern "system" fn query_interface(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(LIST, this, iid, out, answers)
}

extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<List>(this)
}

/// `GetType`.
extern "system" fn kind(this: This) -> u32 {
    list(this).kind
}

/// `Close`: every texture back in the common state first.
extern "system" fn close(this: This) -> HRESULT {
    let l = list(this);
    l.draw().textures.back(&l.host);
    if let Some(s) = l.converted.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        s.back(&l.host);
    }
    // SAFETY: a plain D3D12 call.
    match unsafe { l.host.Close() } {
        Ok(()) => S_OK,
        Err(e) => {
            tracing::warn!(error = %e, "the B580 did not close a command list {}", adapter::messages());
            e.code().0
        }
    }
}

/// `Reset(allocator, pipeline)`: the list records again, from `allocator`, with nothing set.
extern "system" fn reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    let l = list(this);
    // A new recording: its submission takes its own B580 list (`take_for_run`).
    l.fresh_recording.store(true, Ordering::Release);
    *l.recorded() = Recorded::default();
    // The textures the last recording named, let go once the card has run it.
    if let Some(s) = l.converted.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        s.reset();
    }
    let named = std::mem::take(&mut *l.named.lock().unwrap_or_else(|e| e.into_inner()));
    crate::texture::hold_until_done(named, crate::queue::submitted());
    // The memory the last recording handed out, spare once the card has run it.
    let blocks = std::mem::take(&mut *l.scratch.lock().unwrap_or_else(|e| e.into_inner()));
    if !blocks.is_empty() {
        SPARE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((crate::queue::submitted(), blocks));
    }
    {
        let mut d = l.draw();
        let mut textures = std::mem::take(&mut d.textures);
        textures.forget();
        *d = Draw {
            pipeline: pipeline as usize,
            textures,
            ..Default::default()
        };
    }
    // SAFETY: a plain D3D12 call.
    match unsafe { l.host.Reset(&allocator::of(allocator).host, None) } {
        Ok(()) => S_OK,
        Err(e) => {
            tracing::warn!(error = %e, "the B580 did not reset a command list");
            e.code().0
        }
    }
}

/// The console's list method 0x458, `ResetX(allocator, pipeline, flags)`: a reset whose flags
/// only tune the console's command memory (the VIctory projects' notes). The title asserts
/// that it succeeds.
extern "system" fn reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    reset(this, allocator, pipeline)
}

// What the B580 does with the title's draws, for the log.

static DRAWS: AtomicU64 = AtomicU64::new(0);
static SKIPPED: LazyLock<Mutex<HashMap<&'static str, u64>>> = LazyLock::new(Default::default);

/// Counts a draw or dispatch the B580 does not run, and why (in the log on the first and every
/// power of two).
fn skip(why: &'static str) {
    let mut s = SKIPPED.lock().unwrap_or_else(|e| e.into_inner());
    let n = s.entry(why).or_insert(0);
    *n += 1;
    if *n == 1 || n.is_power_of_two() {
        tracing::warn!(times = *n, why, "a title draw the B580 does not run");
    }
}

fn ran() {
    let n = DRAWS.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 4 || n.is_power_of_two() {
        let (made, refused) = pipeline::host_counts();
        let (translated, untranslated, ms) = crate::translate::counts();
        let (windows, bytes, not_in_place) = inplace::counts();
        let (slots, views, views_out) = mirror::counts();
        tracing::info!(
            n,
            pipelines = made,
            pipelines_refused = refused,
            shaders = translated,
            shaders_refused = untranslated,
            translating_ms = ms,
            memory_windows = windows,
            memory_mib = bytes >> 20,
            memory_refused = not_in_place,
            descriptor_slots = slots,
            views,
            views_out,
            "draws and dispatches the B580 ran"
        );
    }
}

/// A buffer of zeros the B580 reads (and writes, as a sink) where a root view names no memory
/// it can take. Root views have no bounds, and translated shaders read records up to 32 bytes
/// times 2^21 past a record view's start, so it is that long: 64 MiB.
fn zeros() -> Option<u64> {
    struct Zeros(#[allow(dead_code)] ID3D12Resource, u64);
    // SAFETY: a D3D12 resource, free-threaded, never changed after it is made.
    unsafe impl Send for Zeros {}
    // SAFETY: as above.
    unsafe impl Sync for Zeros {}
    static ZEROS: OnceLock<Option<Zeros>> = OnceLock::new();
    let made = ZEROS.get_or_init(|| {
        let card = adapter::host().ok()?;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 64 << 20,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain D3D12 calls.
        unsafe {
            card.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut made,
                )
                .ok()?;
            let made = made?;
            let va = made.GetGPUVirtualAddress();
            Some(Zeros(made, va))
        }
    });
    made.as_ref().map(|z| z.1)
}

/// The title's shader-visible heaps last bound on any list: views, samplers (start, records).
static LAST_HEAPS: Mutex<[(u64, u32); 2]> = Mutex::new([(0, 0); 2]);

/// The heaps a list's draws read records from: its own, else the ones last bound on any list.
/// The console's heaps are the device's: the title binds them on some lists only, and the
/// records of a list without them read as zeros (null views: its first full-screen passes
/// came out black).
fn heaps_of(d: &Draw) -> [(u64, u32); 2] {
    let last = *LAST_HEAPS.lock().unwrap_or_else(|e| e.into_inner());
    [0, 1].map(|k| {
        if d.title_heaps[k].0 != 0 {
            d.title_heaps[k]
        } else {
            last[k]
        }
    })
}

/// The value a translated shader reads for a table: its byte offset in the title's heap that
/// holds it (the shader reads the records from there, `mirror.rs`).
fn table(d: &Draw, compute: usize, slot: u8) -> u32 {
    let handle = d.args[compute].tables[usize::from(slot) % PARAMETERS];
    for (k, &(start, count)) in heaps_of(d).iter().enumerate() {
        let record = if k == 1 { 16 } else { 32 };
        if handle >= start && handle < start + u64::from(count) * record {
            return (handle - start) as u32;
        }
    }
    if handle != 0 {
        skip("a table outside the bound heaps (read as their start)");
    }
    0
}

/// The card's address for a root view the translated shader reads at the title's root
/// parameter `slot`, or one of the host's own (the title's records, the table of words).
fn root_view(d: &Draw, compute: usize, slot: u8, words: u64) -> Option<u64> {
    use arclab_shader::emit::{SLOT_RECORDS, SLOT_SAMPLER_RECORDS, SLOT_STRIDES, SLOT_WORDS};
    match slot {
        SLOT_RECORDS | SLOT_SAMPLER_RECORDS => {
            // The whole heap, or none (zeros then): shaders read records anywhere in it.
            let (start, count) = heaps_of(d)[usize::from(slot == SLOT_SAMPLER_RECORDS)];
            let record = if slot == SLOT_SAMPLER_RECORDS { 16 } else { 32 };
            let len = u64::from(count) * record;
            let w = inplace::window(start, len);
            if w.as_ref().is_none_or(|w| start + len > w.end) {
                static TOLD: AtomicU64 = AtomicU64::new(0);
                if TOLD.fetch_add(1, Ordering::Relaxed) < 1 {
                    tracing::warn!(
                        heap = format_args!("{start:#x}"),
                        end = format_args!("{:#x}", start + len),
                        window = ?w.as_ref().map(|w| (format!("{:#x}", w.start), format!("{:#x}", w.end))),
                        regions = %inplace::regions(start, len, 12),
                        "the title's records not all in one window"
                    );
                }
            }
            w.filter(|w| start + len <= w.end).map(|w| w.gpu_address(start))
        }
        SLOT_STRIDES | SLOT_WORDS => Some(words),
        s if usize::from(s) >= PARAMETERS => None,
        // (16 MiB asked: a root view has no bounds, and vertex streams read far past their start)
        s => inplace::gpu_address(d.args[compute].views[usize::from(s)], 16 << 20),
    }
}

/// Brings the B580 list up to date for a draw (`compute` false) or a dispatch; false when the
/// B580 cannot run it (counted in the log).
fn prepare(l: &List, d: &mut Draw, compute: bool, indexed: bool) -> bool {
    if pipeline::left_out_with_ray_tracing(d.pipeline as This) {
        skip("the ray-tracing structure builder's (ARCLAB_RAY_TRACING=1 runs it)");
        return false;
    }
    let Some(hp) = pipeline::host(d.pipeline as This) else {
        skip(if d.pipeline == 0 {
            "no pipeline set"
        } else if pipeline::being_made(d.pipeline as This) {
            "its B580 pipeline is still being made (past the frame's wait)"
        } else {
            "no B580 pipeline for the title's"
        });
        return false;
    };
    if hp.compute != compute {
        skip("a pipeline of the other kind");
        return false;
    }
    let c = usize::from(compute);
    let host = &l.host;
    let Some(heaps) = mirror::heaps() else {
        skip("no B580 descriptor heaps");
        return false;
    };
    let (views, samplers, words) = {
        let h = heaps.lock().unwrap_or_else(|e| e.into_inner());
        (h.views.clone(), h.samplers.clone(), h.words_gpu)
    };
    // SAFETY: plain D3D12 calls on the open list, with live objects of ours.
    unsafe {
        // Heaps first: a root signature that indexes heaps directly is set after them.
        if !d.heaps_bound {
            host.SetDescriptorHeaps(&[Some(views), Some(samplers)]);
            d.heaps_bound = true;
            d.bound_root = [0; 2];
        }
        let p = Arc::as_ptr(&hp) as usize;
        if d.bound_pipeline != p {
            host.SetPipelineState(&hp.pso);
            d.bound_pipeline = p;
        }
        let r = hp.root.as_raw() as usize;
        if d.bound_root[c] != r {
            if compute {
                host.SetComputeRootSignature(&hp.root);
            } else {
                host.SetGraphicsRootSignature(&hp.root);
            }
            d.bound_root[c] = r;
        }
        // The user data each stage reads.
        for (k, stage) in hp.stages.iter().enumerate() {
            let mut words = [0u32; 64];
            for u in &stage.user {
                let value = match u.root {
                    RootType::Constants => {
                        d.args[c].constants[usize::from(u.slot) % PARAMETERS][u.dword as usize % PARAMETERS]
                    }
                    RootType::Table => table(d, c, u.slot),
                    // A dispatch counted in threads: the threads past the count leave (the
                    // translator's partial last group); 0 lets every thread run.
                    RootType::Other(arclab_shader::emit::USER_DISPATCH_THREADS_X) => d.threads_x,
                    _ => 0,
                };
                if let Some(w) = words.get_mut(u.index as usize) {
                    *w = value;
                }
            }
            let n = stage.dwords.min(64);
            if compute {
                host.SetComputeRoot32BitConstants(k as u32, n, words.as_ptr().cast(), 0);
            } else {
                host.SetGraphicsRoot32BitConstants(k as u32, n, words.as_ptr().cast(), 0);
            }
        }
        // Root views: the title's memory in place, its records, the table of words.
        for &(param, slot, kind) in &hp.views {
            let va = match root_view(d, c, slot, words) {
                Some(va) => va,
                None => {
                    skip("a root view of memory not in place (zeros read instead)");
                    static TOLD: AtomicU64 = AtomicU64::new(0);
                    if TOLD.fetch_add(1, Ordering::Relaxed) < 12 {
                        let heaps = heaps_of(d);
                        tracing::warn!(
                            slot,
                            kind,
                            compute,
                            address = format_args!(
                                "{:#x}",
                                d.args[c].views.get(usize::from(slot)).copied().unwrap_or(0)
                            ),
                            view_heap = format_args!("{:#x}+{}", heaps[0].0, heaps[0].1),
                            sampler_heap = format_args!("{:#x}+{}", heaps[1].0, heaps[1].1),
                            "the root view read as zeros"
                        );
                    }
                    match zeros() {
                        Some(z) => z,
                        None => return false,
                    }
                }
            };
            match (compute, kind) {
                (true, ROOT_SRV) => host.SetComputeRootShaderResourceView(param, va),
                (true, ROOT_UAV) => host.SetComputeRootUnorderedAccessView(param, va),
                (true, _) => host.SetComputeRootConstantBufferView(param, va),
                (false, ROOT_SRV) => host.SetGraphicsRootShaderResourceView(param, va),
                (false, ROOT_UAV) => host.SetGraphicsRootUnorderedAccessView(param, va),
                (false, _) => host.SetGraphicsRootConstantBufferView(param, va),
            }
        }
        if !compute {
            let topology = host_topology(d.topology, &hp);
            if d.bound_topology != topology {
                host.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(topology));
                d.bound_topology = topology;
            }
            // Vertex buffers the input layout reads.
            let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
            let mut count = 0;
            for (slot, view) in views.iter_mut().enumerate() {
                if hp.vertex_slots & 1 << slot == 0 {
                    continue;
                }
                count = slot + 1;
                let v = d.vertex[slot];
                if v.address == 0 || v.size == 0 {
                    continue;
                }
                let Some(w) = inplace::window(v.address, u64::from(v.size)) else {
                    skip("a vertex buffer not in place");
                    return false;
                };
                *view = D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: w.gpu_address(v.address),
                    SizeInBytes: v.size.min((w.end - v.address).min(u64::from(u32::MAX)) as u32),
                    StrideInBytes: v.stride,
                };
            }
            if count > 0 {
                host.IASetVertexBuffers(0, Some(&views[..count]));
            }
            if indexed {
                let v = d.index;
                let Some(w) = inplace::window(v.address, u64::from(v.size)) else {
                    skip("an index buffer not in place");
                    return false;
                };
                let view = D3D12_INDEX_BUFFER_VIEW {
                    BufferLocation: w.gpu_address(v.address),
                    SizeInBytes: v.size.min((w.end - v.address).min(u64::from(u32::MAX)) as u32),
                    Format: DXGI_FORMAT(v.format as i32),
                };
                host.IASetIndexBuffer(Some(&view));
            }
        }
    }
    describe_inputs(d, c, &hp);
    true
}

/// `DrawInstanced(vertices, instances, first vertex, first instance)`.
extern "system" fn draw_instanced(
    this: This,
    vertices: u32,
    instances: u32,
    first_vertex: u32,
    first_instance: u32,
) {
    let l = list(this);
    let mut d = l.draw();
    if prepare(l, &mut d, false, false) {
        // SAFETY: a plain D3D12 call on the open list.
        // SAFETY: a plain D3D12 call on the open list.
        sampled(&l.host, || unsafe {
            l.host
                .DrawInstanced(vertices, instances, first_vertex, first_instance)
        });
        note_target(&d);
        ran();
    }
}

/// `DrawIndexedInstanced(indices, instances, first index, base vertex, first instance)`.
extern "system" fn draw_indexed(
    this: This,
    indices: u32,
    instances: u32,
    first_index: u32,
    base_vertex: i32,
    first_instance: u32,
) {
    let l = list(this);
    let mut d = l.draw();
    if prepare(l, &mut d, false, true) {
        // SAFETY: a plain D3D12 call on the open list.
        // SAFETY: a plain D3D12 call on the open list.
        sampled(&l.host, || unsafe {
            l.host
                .DrawIndexedInstanced(indices, instances, first_index, base_vertex, first_instance)
        });
        note_target(&d);
        ran();
    }
}

/// `Dispatch(x, y, z)`.
extern "system" fn dispatch(this: This, x: u32, y: u32, z: u32) {
    let l = list(this);
    let mut d = l.draw();
    if prepare(l, &mut d, true, false) {
        // SAFETY: a plain D3D12 call on the open list.
        unsafe { l.host.Dispatch(x, y, z) };
        ran();
    }
}

/// `ExecuteIndirect(signature, most, arguments, offset, count, count offset)` (0x1e8): the
/// title's draws and dispatches whose arguments its own GPU work wrote. The signatures it makes
/// have one argument each (measured: draw, indexed draw, dispatch, mesh dispatch, and the
/// console's 105); the B580 runs the first three through signatures of its own, reading the
/// arguments and the count where the title's memory holds them, in place.
#[allow(clippy::too_many_arguments)]
/// For experiments: `ARCLAB_LEAVE_OUT` lists methods the B580 leaves out (`indirect`,
/// `indirect_105`, `copies`,
/// `dispatch_x`), to find which one stops the card.
fn left_out_by_choice(name: &str) -> bool {
    static LIST: OnceLock<String> = OnceLock::new();
    LIST.get_or_init(|| std::env::var("ARCLAB_LEAVE_OUT").unwrap_or_default())
        .split(',')
        .any(|n| n.trim() == name)
}

extern "system" fn execute_indirect(
    this: This,
    signature: This,
    most: u32,
    arguments: This,
    offset: u64,
    count: This,
    count_offset: u64,
) {
    if left_out_by_choice("indirect") {
        return skip("indirect runs left out (ARCLAB_LEAVE_OUT)");
    }
    let Some(sig) = crate::query::signature(signature) else {
        skip("an indirect run without its signature");
        return;
    };
    // The console's argument 105 is a dispatch of the same record (the VIctory projects' notes:
    // `DISPATCH_SINGLE`).
    let kind = match crate::query::single_argument(sig) {
        Some(k @ (0..=2)) => k,
        Some(105) if !left_out_by_choice("indirect_105") => 2,
        Some(10) => return skip("an indirect mesh dispatch (not written yet)"),
        _ => return skip("an indirect run of a kind not written yet"),
    };
    if most == 0 || sig.stride == 0 {
        return;
    }
    static TOLD: AtomicU64 = AtomicU64::new(0);
    let n = TOLD.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        tracing::info!(
            n,
            kind,
            stride = sig.stride,
            most,
            counted = !count.is_null(),
            "an indirect run"
        );
    }
    let Some(args) = crate::resource::of(arguments) else {
        return skip("an indirect run without its arguments");
    };
    let at = args.address + offset;
    if crate::query::single_argument(sig) == Some(105) {
        // What the console's 105 records hold when the run is recorded (the card may write them
        // later): counts of groups or of threads, beside the program's group size.
        static TOLD_105: AtomicU64 = AtomicU64::new(0);
        let n = TOLD_105.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 16 || n.is_power_of_two() {
            // SAFETY: the title's argument memory, its first record (12 bytes) at its address.
            let record = unsafe { std::ptr::read_unaligned(at as *const [u32; 3]) };
            let size = pipeline::made(list(this).draw().pipeline as This).map(|p| p.threads);
            tracing::info!(n, ?record, ?size, "an indirect run of the console's 105");
        }
    }
    let Some(w) = inplace::window(at, u64::from(most) * u64::from(sig.stride)) else {
        return skip("indirect arguments not in place");
    };
    if crate::query::single_argument(sig) == Some(105) {
        return dispatch_threads_indirect(this, sig.stride, most, w.gpu_address(at), !count.is_null());
    }
    let counted = match crate::resource::of(count) {
        None => None,
        Some(c) => match inplace::window(c.address + count_offset, 4) {
            Some(cw) => Some((cw.clone(), c.address + count_offset - cw.start)),
            None => return skip("an indirect count not in place"),
        },
    };
    let Some(host_signature) = crate::query::host_signature(kind, sig.stride) else {
        return skip("no B580 command signature");
    };
    let l = list(this);
    let mut d = l.draw();
    if !prepare(l, &mut d, kind == 2, kind == 1) {
        return;
    }
    // SAFETY: a plain D3D12 call on the open list, with buffers over live title memory.
    unsafe {
        l.host.ExecuteIndirect(
            &host_signature,
            most,
            &w.buffer,
            at - w.start,
            counted.as_ref().map(|(cw, _)| &cw.buffer),
            counted.as_ref().map_or(0, |(_, o)| *o),
        )
    };
    if kind != 2 {
        note_target(&d);
    }
    ran();
}

/// An indirect run of the console's argument 105: `most` records of `stride` bytes at the
/// card's address `records`, counts in threads, turned into groups on the card (`threads.rs`).
fn dispatch_threads_indirect(this: This, stride: u32, most: u32, records: u64, counted: bool) {
    if counted {
        return skip("a counted indirect dispatch in threads (not written yet)");
    }
    let l = list(this);
    let mut d = l.draw();
    if pipeline::left_out_with_ray_tracing(d.pipeline as This) {
        return skip("the ray-tracing structure builder's (ARCLAB_RAY_TRACING=1 runs it)");
    }
    let Some(hp) = pipeline::host(d.pipeline as This) else {
        return skip(if pipeline::being_made(d.pipeline as This) {
            "its B580 pipeline is still being made (past the frame's wait)"
        } else {
            "no B580 pipeline for the title's"
        });
    };
    if !hp.compute {
        return skip("an indirect dispatch in threads without a compute pipeline");
    }
    let word = hp.stages.first().and_then(|s| {
        s.user
            .iter()
            .find(|u| u.root == RootType::Other(arclab_shader::emit::USER_DISPATCH_THREADS_X))
            .map(|u| u.index)
    });
    let converted = {
        let mut scratch = l.converted.lock().unwrap_or_else(|e| e.into_inner());
        crate::threads::convert(
            &l.host,
            &mut scratch,
            records,
            stride,
            most,
            hp.threads,
            &hp.root,
            word,
        )
    };
    let (buffer, offset, signature) = match converted {
        Ok(c) => c,
        Err(why) => return skip(why),
    };
    // The converting program took the list's root signature and pipeline: the title's again.
    d.bound_pipeline = 0;
    d.bound_root = [0, 0];
    if !prepare(l, &mut d, true, false) {
        return;
    }
    // Without the word, the record's groups start 4 bytes in.
    let offset = if word.is_some() { offset } else { offset + 4 };
    // SAFETY: a plain D3D12 call on the open list with the converted records.
    unsafe { l.host.ExecuteIndirect(&signature, most, &buffer, offset, None, 0) };
    ran();
}

/// `DispatchX`'s flag: the counts are threads, not groups (the VIctory projects' notes; the
/// ray-tracing structure builder dispatches this way).
const THREAD_DIMENSIONS: u32 = 0x20;

/// The console's list method 0x280, `DispatchX(x, y, z, flags)`: a dispatch with console
/// flags, of which the B580 follows one, counts in threads: as many whole groups of the
/// program's size as hold them. The console runs only the threads asked for; the B580 runs the
/// last groups whole, which the log counts (the VIctory projects saw a stage of the structure
/// builder store past its own structures when its threads were taken for groups).
extern "system" fn dispatch_x(this: This, x: u32, y: u32, z: u32, flags: u32) {
    if flags & THREAD_DIMENSIONS != 0 && left_out_by_choice("dispatch_x") {
        return skip("dispatches counted in threads left out (ARCLAB_LEAVE_OUT)");
    }
    let l = list(this);
    let mut d = l.draw();
    // The programs that ask are told how many threads run along X (the rest of the last group
    // leaves at once, as the console launches only those).
    d.threads_x = if flags & THREAD_DIMENSIONS != 0 { x } else { 0 };
    let prepared = prepare(l, &mut d, true, false);
    d.threads_x = 0;
    if !prepared {
        return;
    }
    let counts = if flags & THREAD_DIMENSIONS != 0 {
        let size = pipeline::host(d.pipeline as This).map_or([1, 1, 1], |p| p.threads.map(|n| n.max(1)));
        let threads = [x, y, z];
        if (0..3).any(|k| !threads[k].is_multiple_of(size[k])) {
            static PARTIAL: AtomicU64 = AtomicU64::new(0);
            let n = PARTIAL.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 4 || n.is_power_of_two() {
                tracing::info!(
                    n,
                    ?threads,
                    ?size,
                    "a dispatch counted in threads, its last groups run whole"
                );
            }
        }
        std::array::from_fn::<u32, 3, _>(|k| threads[k].div_ceil(size[k]))
    } else {
        [x, y, z]
    };
    // SAFETY: a plain D3D12 call on the open list.
    unsafe { l.host.Dispatch(counts[0], counts[1], counts[2]) };
    ran();
}

/// `SetPipelineState(pipeline)`.
extern "system" fn set_pipeline(this: This, pipeline: This) {
    list(this).draw().pipeline = pipeline as usize;
}

/// `SetComputeRootSignature` (C = 1) and `SetGraphicsRootSignature` (C = 0).
extern "system" fn set_root<const C: usize>(this: This, root: This) {
    list(this).draw().roots[C] = root as usize;
}

/// `SetDescriptorHeaps(count, heaps)`: the title's shader-visible heaps, whose records the
/// translated shaders read.
extern "system" fn set_heaps(this: This, count: u32, heaps: *const This) {
    if heaps.is_null() {
        return;
    }
    let mut d = list(this).draw();
    // SAFETY: the title passes `count` heaps.
    let heaps = unsafe { std::slice::from_raw_parts(heaps, count as usize) };
    for &h in heaps {
        // SAFETY: the title's heaps, made by ArcLab.
        let Some(heap) = (unsafe { h.cast::<descriptor::Heap>().as_ref() }) else {
            continue;
        };
        if heap.desc.kind <= descriptor::SAMPLERS {
            d.title_heaps[heap.desc.kind as usize] = (heap.start, heap.desc.count);
            LAST_HEAPS.lock().unwrap_or_else(|e| e.into_inner())[heap.desc.kind as usize] =
                (heap.start, heap.desc.count);
        }
    }
}

/// `SetComputeRootDescriptorTable` and `SetGraphicsRootDescriptorTable(index, handle)`.
extern "system" fn set_table<const C: usize>(this: This, index: u32, handle: u64) {
    if let Some(t) = list(this).draw().args[C].tables.get_mut(index as usize) {
        *t = handle;
    }
}

/// `SetComputeRoot32BitConstant` and `SetGraphicsRoot32BitConstant(index, value, offset)`.
extern "system" fn set_constant<const C: usize>(this: This, index: u32, value: u32, offset: u32) {
    if let Some(w) = list(this).draw().args[C]
        .constants
        .get_mut(index as usize)
        .and_then(|p| p.get_mut(offset as usize))
    {
        *w = value;
    }
}

/// `SetComputeRoot32BitConstants` and `SetGraphicsRoot32BitConstants(index, count, values,
/// offset)`.
extern "system" fn set_constants<const C: usize>(
    this: This,
    index: u32,
    count: u32,
    values: *const u32,
    offset: u32,
) {
    if values.is_null() {
        return;
    }
    let mut d = list(this).draw();
    let Some(p) = d.args[C].constants.get_mut(index as usize) else {
        return;
    };
    // SAFETY: the title passes `count` values.
    let values = unsafe { std::slice::from_raw_parts(values, count as usize) };
    for (i, &v) in values.iter().enumerate() {
        if let Some(w) = p.get_mut(offset as usize + i) {
            *w = v;
        }
    }
}

/// The root view methods (constant buffer, shader resource and unordered access views of
/// compute and graphics), `(index, address)`.
extern "system" fn set_view<const C: usize>(this: This, index: u32, address: u64) {
    if let Some(v) = list(this).draw().args[C].views.get_mut(index as usize) {
        *v = address;
    }
}

/// `IASetVertexBuffers(start, count, views)`.
extern "system" fn set_vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let mut d = list(this).draw();
    for i in 0..count as usize {
        let Some(slot) = d.vertex.get_mut(start as usize + i) else {
            break;
        };
        // SAFETY: the title passes `count` views, or none to unbind.
        *slot = unsafe { views.as_ref().map_or(VertexView::default(), |_| *views.add(i)) };
    }
}

/// `IASetIndexBuffer(view)`.
extern "system" fn set_index_buffer(this: This, view: *const IndexView) {
    // SAFETY: the title's view, or none to unbind.
    list(this).draw().index = unsafe { view.as_ref() }.copied().unwrap_or_default();
}

/// `IASetPrimitiveTopology(topology)`: kept, and set on the B580 list at the next draw
/// ([`host_topology`]).
extern "system" fn set_topology(this: This, topology: u32) {
    if !matches!(topology, 1..=5 | 10..=13 | 17 | 33..=64) {
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| tracing::warn!(topology, "a primitive topology the PC has not"));
        return;
    }
    list(this).draw().topology = topology;
}

/// The B580's topology for a draw with `hp`: the title's own if it set one since the list's
/// reset (its rectangle list, 17, as triangles for the rectangle stage); else the one the
/// pipeline's type gives, as the console takes it (the title sets none for its rectangle
/// draws, and the B580 drew points: the debug layer said the topology was undefined).
fn host_topology(title: u32, hp: &pipeline::HostPipeline) -> i32 {
    match title {
        17 => 4,
        t if t != 0 && !hp.rects => t as i32,
        _ if hp.rects => 4,
        _ => match hp.topology_type {
            1 => 1,
            2 => 2,
            4 => 33,
            _ => 4,
        },
    }
}

/// `RSSetViewports(count, viewports)`.
extern "system" fn set_viewports(this: This, count: u32, viewports: *const D3D12_VIEWPORT) {
    if viewports.is_null() || count == 0 {
        return;
    }
    // SAFETY: the title passes `count` viewports; a plain D3D12 call.
    unsafe {
        let v = std::slice::from_raw_parts(viewports, count.min(16) as usize);
        list(this).host.RSSetViewports(v);
    }
}

/// `RSSetScissorRects(count, rects)`.
extern "system" fn set_scissors(this: This, count: u32, rects: *const RECT) {
    if rects.is_null() || count == 0 {
        return;
    }
    // SAFETY: the title passes `count` rectangles; a plain D3D12 call.
    unsafe {
        let r = std::slice::from_raw_parts(rects, count.min(16) as usize);
        list(this).host.RSSetScissorRects(r);
    }
}

/// `OMSetBlendFactor(factor)`.
extern "system" fn set_blend_factor(this: This, factor: *const [f32; 4]) {
    // SAFETY: the title's factor (null is ones); a plain D3D12 call.
    unsafe { list(this).host.OMSetBlendFactor(factor.as_ref()) };
}

/// `OMSetStencilRef(reference)`.
extern "system" fn set_stencil_ref(this: This, reference: u32) {
    // SAFETY: a plain D3D12 call.
    unsafe { list(this).host.OMSetStencilRef(reference) };
}

/// `OMSetRenderTargets(count, handles, one range, depth handle)`: the B580 views of the
/// title's, their textures moved to the target states.
extern "system" fn set_targets(
    this: This,
    count: u32,
    handles: *const u64,
    one_range: i32,
    depth: *const u64,
) {
    let l = list(this);
    let mut d = l.draw();
    // The targets before go back to the common state, where shaders read them.
    let before = std::mem::take(&mut d.targets);
    for t in &before {
        d.textures.to(&l.host, t, D3D12_RESOURCE_STATE_COMMON);
    }
    let mut cpu: Vec<D3D12_CPU_DESCRIPTOR_HANDLE> = Vec::new();
    let mut targets = Vec::new();
    for i in 0..count.min(8) as usize {
        // SAFETY: the title passes `count` handles, or one handle to a range of them.
        let handle = unsafe {
            if handles.is_null() {
                0
            } else if one_range != 0 {
                *handles + i as u64 * 128
            } else {
                *handles.add(i)
            }
        };
        match descriptor::host_target(handle, false) {
            Some((at, t)) => {
                d.textures.to(&l.host, &t, D3D12_RESOURCE_STATE_RENDER_TARGET);
                cpu.push(at);
                targets.push(t);
            }
            None => {
                skip("a render target with no B580 side (the targets after it are left out)");
                break;
            }
        }
    }
    // SAFETY: the title's depth handle, or none.
    let dsv = match unsafe { depth.as_ref() } {
        Some(&h) => descriptor::host_target(h, true).map(|(at, t)| {
            d.textures.to(&l.host, &t, D3D12_RESOURCE_STATE_DEPTH_WRITE);
            targets.push(t);
            at
        }),
        None => None,
    };
    // SAFETY: a plain D3D12 call with views of ours.
    unsafe {
        l.host.OMSetRenderTargets(
            cpu.len() as u32,
            (!cpu.is_empty()).then_some(cpu.as_ptr()),
            false,
            dsv.as_ref().map(|h| h as *const D3D12_CPU_DESCRIPTOR_HANDLE),
        )
    };
    d.targets = targets;
}

/// For measuring where the title draws: the first draw into each target, in the log (the
/// first 24 targets).
fn note_target(d: &Draw) {
    static SEEN: LazyLock<Mutex<std::collections::HashSet<usize>>> = LazyLock::new(Default::default);
    let Some(t) = d.targets.first() else {
        return;
    };
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < 24 && seen.insert(Arc::as_ptr(t) as usize) {
        tracing::info!(
            width = t.width,
            height = t.height,
            format = t.format.0,
            targets = d.targets.len(),
            "a first draw into a target"
        );
        let mut drawn = DRAWN.lock().unwrap_or_else(|e| e.into_inner());
        if drawn.len() < 4 {
            drawn.push(t.clone());
        }
    }
}

/// For measuring what the B580 does with the title's draws: the pipeline statistics of the
/// first [`SAMPLED`] draws (vertices fetched, vertex shader runs, primitives that reach the
/// rasterizer, pixel shader runs), resolved into a readback buffer and logged by
/// [`sampled_statistics`].
pub(crate) const SAMPLED: u32 = 64;

struct Statistics {
    heap: windows::Win32::Graphics::Direct3D12::ID3D12QueryHeap,
    readback: ID3D12Resource,
    next: std::sync::atomic::AtomicU32,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Statistics {}
// SAFETY: as above.
unsafe impl Sync for Statistics {}

fn statistics() -> Option<&'static Statistics> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_HEAP_TYPE_READBACK, D3D12_QUERY_DATA_PIPELINE_STATISTICS, D3D12_QUERY_HEAP_DESC,
        D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS, D3D12_RESOURCE_STATE_COPY_DEST,
    };
    static MADE: OnceLock<Option<Statistics>> = OnceLock::new();
    MADE.get_or_init(|| {
        let card = adapter::host().ok()?;
        let desc = D3D12_QUERY_HEAP_DESC {
            Type: D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS,
            Count: SAMPLED,
            NodeMask: 0,
        };
        let mut heap = None;
        let rdesc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: u64::from(SAMPLED) * size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS>() as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let mut readback: Option<ID3D12Resource> = None;
        // SAFETY: plain D3D12 calls.
        unsafe {
            card.device.CreateQueryHeap(&desc, &mut heap).ok()?;
            card.device
                .CreateCommittedResource(
                    &props,
                    D3D12_HEAP_FLAG_NONE,
                    &rdesc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut readback,
                )
                .ok()?;
        }
        Some(Statistics {
            heap: heap?,
            readback: readback?,
            next: std::sync::atomic::AtomicU32::new(0),
        })
    })
    .as_ref()
}

/// Whether to sample this draw's statistics (`ARCLAB_DRAW_STATISTICS=1`): its query slot.
fn sample_slot() -> Option<(u32, &'static Statistics)> {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("ARCLAB_DRAW_STATISTICS").is_ok_and(|v| v == "1")) {
        return None;
    }
    let s = statistics()?;
    let slot = s.next.fetch_add(1, Ordering::Relaxed);
    (slot < SAMPLED).then_some((slot, s))
}

/// Records `draw` into `host` between the begin and end of a statistics query, if sampled.
fn sampled(host: &ID3D12GraphicsCommandList, draw: impl FnOnce()) {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_QUERY_DATA_PIPELINE_STATISTICS, D3D12_QUERY_TYPE_PIPELINE_STATISTICS,
    };
    match sample_slot() {
        Some((slot, s)) => {
            // SAFETY: plain D3D12 calls on the open list with objects of ours.
            unsafe {
                host.BeginQuery(&s.heap, D3D12_QUERY_TYPE_PIPELINE_STATISTICS, slot);
                draw();
                host.EndQuery(&s.heap, D3D12_QUERY_TYPE_PIPELINE_STATISTICS, slot);
                host.ResolveQueryData(
                    &s.heap,
                    D3D12_QUERY_TYPE_PIPELINE_STATISTICS,
                    slot,
                    1,
                    &s.readback,
                    u64::from(slot) * size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS>() as u64,
                );
            }
        }
        None => draw(),
    }
}

/// Logs the statistics of the sampled draws (once, when called after they ran).
pub(crate) fn sampled_statistics() {
    use windows::Win32::Graphics::Direct3D12::D3D12_QUERY_DATA_PIPELINE_STATISTICS;
    static TOLD: std::sync::Once = std::sync::Once::new();
    let Some(s) = statistics() else { return };
    let used = s.next.load(Ordering::Relaxed).min(SAMPLED) as usize;
    if used == 0 {
        return;
    }
    TOLD.call_once(|| {
        let mut at: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: the readback buffer, mapped while it is read.
        unsafe {
            if s.readback.Map(0, None, Some(&mut at)).is_err() {
                return;
            }
            let all = std::slice::from_raw_parts(at.cast::<D3D12_QUERY_DATA_PIPELINE_STATISTICS>(), used);
            for (k, q) in all.iter().enumerate() {
                tracing::info!(
                    draw = k,
                    vertices = q.IAVertices,
                    vertex_shader_runs = q.VSInvocations,
                    primitives_in = q.CInvocations,
                    primitives_out = q.CPrimitives,
                    pixel_shader_runs = q.PSInvocations,
                    compute_runs = q.CSInvocations,
                    "a sampled draw's statistics"
                );
            }
            s.readback.Unmap(0, None);
        }
        let messages = adapter::messages();
        if !messages.is_empty() {
            tracing::warn!(messages = %messages.chars().take(6000).collect::<String>(), "the debug layer's messages");
        }
    });
}

/// For measuring what draws read (`ARCLAB_DRAW_STATISTICS=1`): for the first draws of the
/// first pipelines, each table's first records (their views: kind, address, size, format,
/// whether the texture is one the card renders to) and each root view's address.
fn describe_inputs(d: &Draw, compute: usize, hp: &pipeline::HostPipeline) {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("ARCLAB_DRAW_STATISTICS").is_ok_and(|v| v == "1")) {
        return;
    }
    static SEEN: LazyLock<Mutex<HashMap<usize, u32>>> = LazyLock::new(Default::default);
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let key = std::ptr::from_ref(hp) as usize;
        if seen.len() >= 12 && !seen.contains_key(&key) {
            return;
        }
        let n = seen.entry(key).or_insert(0);
        *n += 1;
        if *n > 2 {
            return;
        }
    }
    for (k, stage) in hp.stages.iter().enumerate() {
        for u in &stage.user {
            match u.root {
                RootType::Table => {
                    let handle = d.args[compute].tables[usize::from(u.slot) % PARAMETERS];
                    let sampler = d.title_heaps[1].0 <= handle
                        && handle < d.title_heaps[1].0 + u64::from(d.title_heaps[1].1) * 16;
                    for r in 0..4u64 {
                        let at = handle + r * if sampler { 16 } else { 32 };
                        let Some(rec) = (!sampler).then(|| descriptor::record_at(at)).flatten() else {
                            if r == 0 {
                                tracing::info!(
                                    stage = k,
                                    slot = u.slot,
                                    sampler,
                                    handle = format_args!("{handle:#x}"),
                                    "a draw's table (no record of ArcLab's)"
                                );
                            }
                            break;
                        };
                        let Some(v) = descriptor::view(rec.id) else {
                            continue;
                        };
                        let rd = descriptor::resource_desc(&v.resource);
                        tracing::info!(
                            stage = k,
                            slot = u.slot,
                            record = r,
                            kind = ?v.kind,
                            pool = rec.pool,
                            address = format_args!("{:#x}", v.address),
                            width = rd.width,
                            height = rd.height,
                            format = rd.format,
                            layout = format_args!("{:#x}", rd.layout),
                            flags = format_args!("{:#x}", rd.flags),
                            "a draw's table record"
                        );
                    }
                }
                RootType::Constants => {}
                _ => {}
            }
        }
    }
    for &(param, slot, kind) in &hp.views {
        let address = d.args[compute].views.get(usize::from(slot)).copied().unwrap_or(0);
        tracing::info!(
            param,
            slot,
            kind,
            address = format_args!("{address:#x}"),
            "a draw's root view"
        );
    }
    let constants: Vec<String> = hp
        .stages
        .iter()
        .flat_map(|s| s.user.iter())
        .filter(|u| u.root == RootType::Constants)
        .map(|u| {
            format!(
                "{}:{}={:#x}",
                u.slot,
                u.dword,
                d.args[compute].constants[usize::from(u.slot) % PARAMETERS][u.dword as usize % PARAMETERS]
            )
        })
        .collect();
    tracing::info!(constants = ?constants, rects = hp.rects, "a draw's root constants");
}

/// The first targets the title draws into, for the captures (`present.rs`).
pub(crate) static DRAWN: Mutex<Vec<Arc<HostTexture>>> = Mutex::new(Vec::new());

/// `ClearRenderTargetView(view, colour, rect count, rects)`: on the view's B580 texture.
extern "system" fn clear_rtv(this: This, rtv: u64, colour: *const [f32; 4], count: u32, rects: *const RECT) {
    let Some((handle, texture)) = descriptor::host_target(rtv, false) else {
        skip("a clear of a render target with no B580 side");
        return;
    };
    // SAFETY: the title's colour (null is taken as black).
    let mut colour = unsafe { colour.as_ref() }.copied().unwrap_or([0.0; 4]);
    // For measuring what draws write: `ARCLAB_DEBUG_CLEAR=1` clears to magenta.
    static DEBUG: OnceLock<bool> = OnceLock::new();
    if *DEBUG.get_or_init(|| std::env::var("ARCLAB_DEBUG_CLEAR").is_ok_and(|v| v == "1")) {
        colour = [1.0, 0.0, 1.0, 1.0];
    }
    let l = list(this);
    let mut d = l.draw();
    d.textures
        .to(&l.host, &texture, D3D12_RESOURCE_STATE_RENDER_TARGET);
    let rects = (count > 0 && !rects.is_null())
        // SAFETY: the title passes `count` rectangles.
        .then(|| unsafe { std::slice::from_raw_parts(rects, count as usize) });
    // SAFETY: a plain D3D12 call on the list's B580 list.
    unsafe { l.host.ClearRenderTargetView(handle, &colour, rects) };
}

/// `ClearDepthStencilView(view, flags, depth, stencil, rect count, rects)`.
extern "system" fn clear_dsv(
    this: This,
    dsv: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const RECT,
) {
    let Some((handle, texture)) = descriptor::host_target(dsv, true) else {
        skip("a clear of a depth target with no B580 side");
        return;
    };
    let l = list(this);
    let mut d = l.draw();
    d.textures.to(&l.host, &texture, D3D12_RESOURCE_STATE_DEPTH_WRITE);
    let rects = (count > 0 && !rects.is_null())
        // SAFETY: the title passes `count` rectangles.
        .then(|| unsafe { std::slice::from_raw_parts(rects, count as usize) });
    // SAFETY: a plain D3D12 call on the list's B580 list.
    unsafe {
        l.host
            .ClearDepthStencilView(handle, D3D12_CLEAR_FLAGS(flags as i32 & 3), depth, stencil, rects)
    };
}

/// Counts a copy of the title's the B580 does not make, and why (in the log on the first and
/// every power of two).
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BOX, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_TEXTURE_COPY_LOCATION,
    D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
};

/// `D3D12_TEXTURE_COPY_LOCATION` with the title's resource: a subresource (type 0, its index in
/// the first word) or a placed footprint in a buffer (type 1).
#[repr(C)]
struct CopyLocation {
    resource: This,
    kind: u32,
    _pad: u32,
    words: [u32; 8],
}

/// The B580 textures of a copy between two textures of the title's, when the B580 can make it:
/// both have B580 sides of the same format (stand-ins are not mixed with the formats they stand
/// in for).
/// The size of subresource `index` of the B580 texture (width, height, depth), if the texture
/// has it: mips, array slices and planes (depth with stencil has two) as the PC numbers them.
fn subresource_size(t: &HostTexture, index: u32) -> Option<[u32; 3]> {
    // SAFETY: a plain D3D12 call on a live texture.
    let desc = unsafe { t.texture.GetDesc() };
    let mips = u32::from(desc.MipLevels.max(1));
    let three_d = desc.Dimension == windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let slices = if three_d {
        1
    } else {
        u32::from(desc.DepthOrArraySize.max(1))
    };
    let planes = if matches!(desc.Format.0, 19 | 20 | 44 | 45) {
        2
    } else {
        1
    };
    if index >= mips * slices * planes {
        return None;
    }
    let mip = index % mips;
    let w = ((desc.Width >> mip) as u32).max(1);
    let h = (desc.Height >> mip).max(1);
    let d = if three_d {
        (u32::from(desc.DepthOrArraySize) >> mip).max(1)
    } else {
        1
    };
    // Block-compressed formats are copied in whole 4x4 blocks: their sizes rounded up.
    let blocks = matches!(desc.Format.0, 70..=84 | 94..=99);
    Some(if blocks {
        [w.next_multiple_of(4), h.next_multiple_of(4), d]
    } else {
        [w, h, d]
    })
}

/// Whether a copy of `region` (the whole source subresource when `None`) from subresource
/// `from_index` of `from` to `(x, y, z)` in subresource `to_index` of `to` stays inside both:
/// a copy past a texture's end faults the card.
fn copy_fits(
    to: &HostTexture,
    to_index: u32,
    at: [u32; 3],
    from: &HostTexture,
    from_index: u32,
    region: Option<&D3D12_BOX>,
) -> bool {
    let (Some(dst), Some(src)) = (subresource_size(to, to_index), subresource_size(from, from_index)) else {
        return false;
    };
    let (start, end) = match region {
        Some(b) => ([b.left, b.top, b.front], [b.right, b.bottom, b.back]),
        None => ([0; 3], src),
    };
    (0..3).all(|k| start[k] < end[k] && end[k] <= src[k] && at[k] + (end[k] - start[k]) <= dst[k])
}

fn copy_textures(dst: This, src: This) -> Result<(Arc<HostTexture>, Arc<HostTexture>), &'static str> {
    let (Some(dr), Some(sr)) = (crate::resource::of(dst), crate::resource::of(src)) else {
        return Err("a texture copy without its resources");
    };
    if dr.desc.dimension == crate::resource::BUFFER || sr.desc.dimension == crate::resource::BUFFER {
        return Err("a texture copy with a buffer as a texture");
    }
    let (Some(to), Some(from)) = (
        crate::texture::of(dr.address, &dr.desc),
        crate::texture::of(sr.address, &sr.desc),
    ) else {
        return Err("a texture copy without B580 textures");
    };
    if to.format != from.format {
        return Err("a texture copy between B580 formats that differ");
    }
    Ok((to, from))
}

/// The console's list method 0x2a8, `CopyTextureRegionX(destination, x, y, z, source, box,
/// flags)`: a copy between two textures on the B580 (copies from or to a buffer's placed
/// footprint are in the log). Both textures are back in the common state after it, as ArcLab's
/// lists keep them.
#[allow(clippy::too_many_arguments)]
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    region: *const [u32; 6],
    _flags: u32,
) {
    if left_out_by_choice("copies") {
        return not_copied("texture copies left out (ARCLAB_LEAVE_OUT)");
    }
    // SAFETY: the title's locations (null is refused).
    let (Some(dst), Some(src)) = (unsafe { dst.as_ref() }, unsafe { src.as_ref() }) else {
        return not_copied("a texture copy without its locations");
    };
    if dst.kind != 0 || src.kind != 0 {
        return not_copied("a texture copy to or from a buffer (not written yet)");
    }
    let (to, from) = match copy_textures(dst.resource, src.resource) {
        Ok(t) => t,
        Err(why) => return not_copied(why),
    };
    // SAFETY: the title's box (null is the whole subresource).
    let region = unsafe { region.as_ref() }.map(|b| D3D12_BOX {
        left: b[0],
        top: b[1],
        front: b[2],
        right: b[3],
        bottom: b[4],
        back: b[5],
    });
    if (to.depth.is_some() || from.depth.is_some()) && (region.is_some() || x | y | z != 0) {
        return not_copied("a part of a depth texture copied (whole subresources only)");
    }
    if !copy_fits(&to, dst.words[0], [x, y, z], &from, src.words[0], region.as_ref()) {
        return not_copied("a texture copy past a B580 texture's subresources");
    }
    let l = list(this);
    let mut d = l.draw();
    d.textures.to(&l.host, &from, D3D12_RESOURCE_STATE_COPY_SOURCE);
    d.textures.to(&l.host, &to, D3D12_RESOURCE_STATE_COPY_DEST);
    let location = |t: &HostTexture, index: u32| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: borrowed for the call.
        pResource: unsafe { std::mem::transmute_copy(&t.texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index,
        },
    };
    let (at, of) = (location(&to, dst.words[0]), location(&from, src.words[0]));
    // SAFETY: a plain D3D12 call on the open list with live textures.
    unsafe {
        l.host
            .CopyTextureRegion(&at, x, y, z, &of, region.as_ref().map(|b| b as *const D3D12_BOX))
    };
    d.textures.to(&l.host, &to, D3D12_RESOURCE_STATE_COMMON);
    d.textures.to(&l.host, &from, D3D12_RESOURCE_STATE_COMMON);
    l.named
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend([to, from]);
}

/// The console's list method 0x2b0, `CopyResourceX(destination, source, flags)`: two buffers
/// copied where the title's memory holds them, two textures on the B580.
extern "system" fn copy_resource_x(this: This, dst: This, src: This, _flags: u32) {
    if left_out_by_choice("copies") {
        return not_copied("resource copies left out (ARCLAB_LEAVE_OUT)");
    }
    let (Some(dr), Some(sr)) = (crate::resource::of(dst), crate::resource::of(src)) else {
        return not_copied("a resource copy without its resources");
    };
    if dr.desc.dimension == crate::resource::BUFFER && sr.desc.dimension == crate::resource::BUFFER {
        if let Err(why) = inplace::copy(&list(this).host, dr.address, sr.address, dr.size.min(sr.size)) {
            not_copied(why);
        }
        return;
    }
    let (to, from) = match copy_textures(dst, src) {
        Ok(t) => t,
        Err(why) => return not_copied(why),
    };
    // SAFETY: plain D3D12 calls on live textures.
    let (a, b) = unsafe { (to.texture.GetDesc(), from.texture.GetDesc()) };
    if (a.Width, a.Height, a.DepthOrArraySize, a.MipLevels)
        != (b.Width, b.Height, b.DepthOrArraySize, b.MipLevels)
    {
        return not_copied("a resource copy between B580 textures of other shapes");
    }
    let l = list(this);
    let mut d = l.draw();
    d.textures.to(&l.host, &from, D3D12_RESOURCE_STATE_COPY_SOURCE);
    d.textures.to(&l.host, &to, D3D12_RESOURCE_STATE_COPY_DEST);
    // SAFETY: a plain D3D12 call on the open list with live textures of one description.
    unsafe { l.host.CopyResource(&to.texture, &from.texture) };
    d.textures.to(&l.host, &to, D3D12_RESOURCE_STATE_COMMON);
    d.textures.to(&l.host, &from, D3D12_RESOURCE_STATE_COMMON);
    l.named
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend([to, from]);
}

fn not_copied(why: &'static str) {
    static NOT: LazyLock<Mutex<HashMap<&'static str, u64>>> = LazyLock::new(Default::default);
    let mut s = NOT.lock().unwrap_or_else(|e| e.into_inner());
    let n = s.entry(why).or_insert(0);
    *n += 1;
    if *n == 1 || n.is_power_of_two() {
        tracing::warn!(times = *n, why, "a title copy the B580 does not make");
    }
}

/// `CopyBufferRegion(destination, its offset, source, its offset, bytes)`: the card copies
/// between the title's buffers where they are (`inplace::copy`).
extern "system" fn copy_buffer_region(
    this: This,
    dst: This,
    dst_offset: u64,
    src: This,
    src_offset: u64,
    bytes: u64,
) {
    // For experiments: `ARCLAB_COPY=off` leaves the title's buffer copies out.
    static OFF: OnceLock<bool> = OnceLock::new();
    if *OFF.get_or_init(|| std::env::var("ARCLAB_COPY").is_ok_and(|v| v == "off")) {
        not_copied("buffer copies left out (ARCLAB_COPY=off)");
        return;
    }
    let (Some(d), Some(s)) = (crate::resource::of(dst), crate::resource::of(src)) else {
        not_copied("a buffer copy without its buffers");
        return;
    };
    if let Err(why) = inplace::copy(
        &list(this).host,
        d.address + dst_offset,
        s.address + src_offset,
        bytes,
    ) {
        not_copied(why);
    }
}

/// The console's list method 0x1f0, `CopyMemoryToMemoryX(destination, source, bytes, flags)`
/// (the VIctory projects' notes): GPU addresses, which are title memory; the card copies them
/// where they are, as `CopyBufferRegion` does.
extern "system" fn copy_memory(this: This, dst: u64, src: u64, bytes: u64, _flags: u32) {
    if dst == 0 || src == 0 {
        not_copied("a memory copy with no address");
        return;
    }
    if let Err(why) = inplace::copy(&list(this).host, dst, src, bytes) {
        not_copied(why);
    }
}

/// Waits for every unordered access before to finish before anything after runs: the
/// console's syncs at the top and bottom of the pipe (0x418, 0x420) and its barrier groups
/// (0x490), whose layouts the B580 does not follow but whose order it must.
fn uav_barrier(this: This) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: ManuallyDrop::new(None),
            }),
        },
    };
    // SAFETY: a plain D3D12 call on the open list.
    unsafe { list(this).host.ResourceBarrier(&[barrier]) };
}

/// The console's list method 0x490, the enhanced barriers `(group count, groups)`.
extern "system" fn barrier_groups(this: This, _count: u32, _groups: *const u8) {
    uav_barrier(this);
}

/// The console's list methods 0x418 and 0x420: syncs at the top and bottom of the pipe.
extern "system" fn sync(this: This) {
    uav_barrier(this);
}

/// Methods whose effect the B580 leaves out for now: `OMSetDepthBounds` (pipelines are made
/// without depth bounds), `RSSetShadingRate`, the console's pixel shader depth order (0x258)
/// and its method 0x470.
extern "system" fn left_out(_this: This) {}

/// The console's list methods 0x238 and 0x240: write a value when the work before is done,
/// `(address, value, flush, flags)`, 32 and 64 bits; the 64-bit one writes the GPU's
/// timestamp then with flag 1, the processor's with flag 2 (the VIctory projects' notes).
/// Done when the B580 has run the list (`watch.rs`).
extern "system" fn write32(this: This, address: u64, value: u32, _flush: u32, _flags: u32) {
    list(this).recorded().writes.push(crate::watch::Write {
        address,
        value: crate::watch::Value::Plain(u64::from(value)),
        bytes: 4,
    });
}

extern "system" fn write64(this: This, address: u64, value: u64, _flush: u32, flags: u32) {
    let value = match flags {
        1 => crate::watch::Value::GpuTime,
        2 => crate::watch::Value::SystemTime,
        _ => crate::watch::Value::Plain(value),
    };
    list(this).recorded().writes.push(crate::watch::Write {
        address,
        value,
        bytes: 8,
    });
}

/// The console's list methods 0x248 and 0x250: the GPU waits until a value in memory
/// compares with `reference` as asked, `(address, comparison, reference)`, 32 and 64 bits.
/// The title orders work between its queues this way.
extern "system" fn wait32(this: This, address: u64, comparison: u32, reference: u64) {
    list(this).recorded().waits.push(MemoryWait {
        address,
        comparison,
        reference,
        wide: false,
    });
}

extern "system" fn wait64(this: This, address: u64, comparison: u32, reference: u64) {
    list(this).recorded().waits.push(MemoryWait {
        address,
        comparison,
        reference,
        wide: true,
    });
}

/// The list's table: what ArcLab has written, then [`object::missing`] everywhere else.
/// Slots from `ExecuteIndirect` (0x1e8) on are those of the layout that goes with
/// `ID3D12Device11`.
static FUNCTIONS: Table = {
    let mut t = missing_table!(LIST);
    t.0[0] = query_interface as *const ();
    t.0[1] = object::add_ref as *const ();
    t.0[2] = release as *const ();
    t.0[6] = crate::object::set_name as *const ();
    t.0[7] = device::parent as *const ();
    t.0[8] = kind as *const ();
    t.0[9] = close as *const ();
    t.0[10] = reset as *const ();
    t.0[12] = draw_instanced as *const ();
    t.0[13] = draw_indexed as *const ();
    t.0[14] = dispatch as *const ();
    t.0[15] = copy_buffer_region as *const (); // 0x78
    t.0[20] = set_topology as *const ();
    t.0[21] = set_viewports as *const ();
    t.0[22] = set_scissors as *const ();
    t.0[23] = set_blend_factor as *const ();
    t.0[24] = set_stencil_ref as *const ();
    t.0[25] = set_pipeline as *const ();
    t.0[26] = resource_barrier as *const (); // 0xd0
    t.0[32] = set_heaps as *const ();
    t.0[33] = set_root::<1> as *const ();
    t.0[34] = set_root::<0> as *const ();
    t.0[35] = set_table::<1> as *const ();
    t.0[36] = set_table::<0> as *const ();
    t.0[37] = set_constant::<1> as *const ();
    t.0[38] = set_constant::<0> as *const ();
    t.0[39] = set_constants::<1> as *const ();
    t.0[40] = set_constants::<0> as *const ();
    t.0[41] = set_view::<1> as *const ();
    t.0[42] = set_view::<0> as *const ();
    t.0[43] = set_view::<1> as *const ();
    t.0[44] = set_view::<0> as *const ();
    t.0[45] = set_view::<1> as *const ();
    t.0[46] = set_view::<0> as *const ();
    t.0[47] = set_index_buffer as *const ();
    t.0[48] = set_vertex_buffers as *const ();
    t.0[50] = set_targets as *const ();
    t.0[51] = clear_dsv as *const ();
    t.0[52] = clear_rtv as *const (); // 0x1a0
    t.0[61] = execute_indirect as *const (); // 0x1e8
    t.0[62] = copy_memory as *const (); // 0x1f0
    t.0[70] = left_out as *const (); // 0x230
    t.0[71] = write32 as *const (); // 0x238
    t.0[72] = write64 as *const (); // 0x240
    t.0[73] = wait32 as *const (); // 0x248
    t.0[74] = wait64 as *const (); // 0x250
    t.0[75] = left_out as *const (); // 0x258
    t.0[80] = dispatch_x as *const (); // 0x280
    t.0[85] = copy_texture_region_x as *const (); // 0x2a8
    t.0[86] = copy_resource_x as *const (); // 0x2b0
    t.0[126] = left_out as *const (); // 0x3f0
    t.0[131] = sync as *const (); // 0x418
    t.0[132] = sync as *const (); // 0x420
    t.0[139] = reset_x as *const (); // 0x458
    t.0[142] = left_out as *const (); // 0x470
    t.0[146] = barrier_groups as *const (); // 0x490
    t.0[148] = allocate as *const (); // 0x4a0
    t
};

#[cfg(test)]
mod tests {
    use super::{BLOCK, Block};

    #[test]
    fn list_memory_is_handed_out_aligned_and_inside_its_block() {
        let mut b = Block::new(100).expect("a block");
        assert!(b.size >= BLOCK && b.size.is_multiple_of(64 << 10));
        let first = b.take(640, 16).expect("room");
        assert_eq!(first % 16, 0);
        assert_eq!(first, b.at, "the first piece starts the block");
        let second = b.take(10, 256).expect("room");
        assert_eq!(second % 256, 0);
        assert!(second >= first + 640);
        // What is left is too small for this one.
        assert_eq!(b.take(b.size, 16), None);
        // The memory is the processor's: written and read back.
        // SAFETY: inside the block, handed out above.
        unsafe {
            (second as *mut u64).write(0x1234_5678);
            assert_eq!((second as *const u64).read(), 0x1234_5678);
        }
    }
}
