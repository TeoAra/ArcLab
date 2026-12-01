//! Descriptors as the title sees them: records in plain memory, at handles that are
//! addresses (the processor's and the card's alike, as on the console).
//!
//! Record sizes are the console's: 32 bytes for views (constant buffer, shader resource and
//! unordered access views), the size of the console GPU's image descriptors, and 16 bytes for
//! samplers (the VIctory projects' notes). The title copies records itself, by those sizes.
//! Render target and depth views are records of ArcLab's own; 128 bytes leaves room for any
//! stride the title assumes.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::ID3D12DescriptorHeap;
use windows::core::Interface;

use crate::object::{
    self, DESCRIPTOR_HEAP, E_INVALIDARG, E_OUTOFMEMORY, HRESULT, Iid, Object, PAGEABLE_IIDS, Table, This,
    iid_of, missing_table,
};
use crate::{device, resource};

/// `D3D12_DESCRIPTOR_HEAP_TYPE`s.
pub const VIEWS: u32 = 0;
pub const SAMPLERS: u32 = 1;
pub const TARGETS: u32 = 2;
pub const DEPTH: u32 = 3;

/// The size of a record in heaps of type `kind`.
pub fn increment(kind: u32) -> Option<u32> {
    match kind {
        VIEWS => Some(32),
        SAMPLERS => Some(16),
        TARGETS | DEPTH => Some(128),
        _ => None,
    }
}

/// Device method `GetDescriptorHandleIncrementSize(kind)`.
pub extern "system" fn increment_size(_device: This, kind: u32) -> u32 {
    increment(kind).unwrap_or_else(|| {
        tracing::warn!(kind, "a descriptor size asked for a heap type with no records");
        0
    })
}

/// `D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE`.
pub const SHADER_VISIBLE: u32 = 1;

/// `D3D12_DESCRIPTOR_HEAP_DESC`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct HeapDesc {
    pub kind: u32,
    pub count: u32,
    pub flags: u32,
    pub nodes: u32,
}

/// What the title may pass after the description: memory of its own for the records, its
/// address and size in bytes (the VIctory projects' notes; older titles pass the plain
/// description). It is taken to be there when its size is the heap's.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Placement {
    address: u64,
    size: u64,
}

/// Memory ArcLab allocated for a heap's records, zeroed: whole pages of its own, which the card
/// can read in place (translated shaders read the records).
struct Owned {
    at: *mut u8,
}

impl Drop for Owned {
    fn drop(&mut self) {
        use windows::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
        // SAFETY: allocated by `VirtualAlloc` as a whole.
        let _ = unsafe { VirtualFree(self.at.cast(), 0, MEM_RELEASE) };
    }
}

/// The largest shader-visible view heap and sampler heap the title has made: records are read
/// inside them (`arclab-shader`'s `Records`).
pub static LARGEST: [std::sync::atomic::AtomicU32; 2] = [const { std::sync::atomic::AtomicU32::new(0) }; 2];

/// A console descriptor heap: records at `start`, in the title's memory or in memory of
/// ArcLab's.
#[repr(C)]
pub struct Heap {
    object: Object,
    pub desc: HeapDesc,
    /// The first record's address: the heap's processor and GPU handle alike.
    pub start: u64,
    owned: Option<Owned>,
}

fn heap<'a>(this: This) -> &'a Heap {
    // SAFETY: called from heap methods only, with a heap.
    unsafe { &*this.cast::<Heap>() }
}

const HEAP_IIDS: [Iid; 1] = [iid_of(ID3D12DescriptorHeap::IID)];

fn answers(iid: &Iid) -> bool {
    HEAP_IIDS.contains(iid) || PAGEABLE_IIDS.contains(iid)
}

/// How many heaps the log describes one by one (later ones at the debug level).
const DESCRIBED: u64 = 64;

/// Device method `CreateDescriptorHeap(desc, iid, out)`.
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn create_heap(
    _device: This,
    desc: *const HeapDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title's description (null is refused).
    let Some(&d) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let Some(size) = increment(d.kind).map(|i| u64::from(i) * u64::from(d.count.max(1))) else {
        tracing::warn!(?d, "a descriptor heap of a type with no records");
        return E_INVALIDARG;
    };
    // SAFETY: read as a hint only: a title that passes the plain description has its own
    // stack or data there.
    let placement = unsafe { desc.add(1).cast::<Placement>().read_unaligned() };
    let placed = placement.address != 0 && placement.size == size;
    let (start, owned) = if placed {
        (placement.address, None)
    } else {
        use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        // SAFETY: fresh zeroed pages of ours.
        let at = unsafe { VirtualAlloc(None, size as usize, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }
            .cast::<u8>();
        if at.is_null() {
            return E_OUTOFMEMORY;
        }
        (at as u64, Some(Owned { at }))
    };
    if d.flags & SHADER_VISIBLE != 0 && d.kind <= SAMPLERS {
        LARGEST[d.kind as usize].fetch_max(d.count, Ordering::Relaxed);
    }
    // Translated shaders read the records of the shader-visible view heap through one view of
    // the card's (`mirror.rs`), which the card has only inside one allocation; the title places
    // its 38 MiB heap over three of its physical allocations side by side, and the records
    // past the first came out as zeros (null views, black passes). Made one allocation here,
    // before the title writes its records.
    if placed && d.flags & SHADER_VISIBLE != 0 && d.kind == VIEWS {
        // SAFETY: the title's heap memory, just handed over; nothing uses it yet.
        let one = unsafe { arclab_system::xmem::make_one_view(start as usize, size as usize) };
        tracing::info!(
            one,
            start = format_args!("{start:#x}"),
            bytes = size,
            "the title's view heap made one allocation for the card"
        );
    }
    static MADE: AtomicU64 = AtomicU64::new(0);
    if MADE.fetch_add(1, Ordering::Relaxed) < DESCRIBED {
        tracing::info!(
            kind = d.kind,
            count = d.count,
            shader_visible = d.flags & SHADER_VISIBLE != 0,
            flags = format_args!("{:#x}", d.flags),
            placed,
            start = format_args!("{start:#x}"),
            bytes = size,
            "descriptor heap"
        );
    }
    let heap = Box::new(Heap {
        object: Object::new(&HEAP_FUNCTIONS),
        desc: d,
        start,
        owned,
    });
    object::hand_out(DESCRIPTOR_HEAP, heap, iid, out, answers)
}

extern "system" fn heap_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(DESCRIPTOR_HEAP, this, iid, out, answers)
}

extern "system" fn heap_release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}

/// `GetCPUDescriptorHandleForHeapStart` and `GetGPUDescriptorHandleForHeapStart`: the same
/// address. The title takes the handle back as a value, not through a pointer (the VIctory
/// projects' notes).
extern "system" fn heap_start(this: This) -> u64 {
    heap(this).start
}

/// The descriptor heap's table: what ArcLab has written, then [`object::missing`] elsewhere.
static HEAP_FUNCTIONS: Table = {
    let mut t = missing_table!(DESCRIPTOR_HEAP);
    t.0[0] = heap_query as *const ();
    t.0[1] = object::add_ref as *const ();
    t.0[2] = heap_release as *const ();
    t.0[6] = crate::object::set_name as *const ();
    t.0[7] = device::parent as *const ();
    t.0[9] = heap_start as *const ();
    t.0[10] = heap_start as *const ();
    t
};

// Views.
//
// A view is a description of memory: the resource's address and description and the view's
// own description, as on the console, where a descriptor holds an address and the hardware
// fields. ArcLab keeps every distinct view once, by number, and writes into the title's
// record that number, a tag, the slot of the view's B580 descriptor (0 until the B580 side is
// made: slot 0 will hold a null view, as a zeroed record means), and for buffer views the
// address and length. The title copies records itself, a whole record at a time, so a
// record has to carry everything about its view.

/// The kinds of views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum ViewKind {
    Constant = 1,
    Shader = 2,
    Unordered = 3,
    Target = 4,
    Depth = 5,
    Sampler = 6,
    ConsoleSampler = 7,
}

/// A view as the title described it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct View {
    pub kind: ViewKind,
    /// Where the viewed memory starts: a resource's address or a constant buffer's; 0 for
    /// none (a null view, a sampler).
    pub address: u64,
    /// The viewed resource's description as words (zeros when there is none).
    pub resource: [u32; 14],
    /// The view's description as words, as many as the title passes (zeros after them, and
    /// all zeros when it passed none).
    pub desc: [u32; 27],
    /// An unordered access view's counter: that resource's address.
    pub counter: u64,
}

/// Every distinct view, by number; 0 is no view.
struct Views {
    numbers: HashMap<View, u32>,
    all: Vec<View>,
}

static TABLE: std::sync::LazyLock<Mutex<Views>> = std::sync::LazyLock::new(|| {
    Mutex::new(Views {
        numbers: HashMap::new(),
        all: Vec::new(),
    })
});

/// The number of `view`, given one if it is new.
fn number(view: View) -> u32 {
    let mut views = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&n) = views.numbers.get(&view) {
        return n;
    }
    views.all.push(view.clone());
    let n = views.all.len() as u32;
    views.numbers.insert(view, n);
    n
}

/// The view numbered `n`.
pub fn view(n: u32) -> Option<View> {
    let views = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    views.all.get((n as usize).checked_sub(1)?).cloned()
}

/// How many distinct views there are.
pub fn views() -> usize {
    TABLE.lock().unwrap_or_else(|e| e.into_inner()).all.len()
}

/// Marks a record as ArcLab's.
pub const TAG: u32 = u32::from_le_bytes(*b"ALvw");

/// What ArcLab writes in a view's record: 32 bytes; a sampler's record is the first 16.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    /// The slot of the view's B580 descriptor: 0 until the B580 side is made.
    pub pool: u32,
    pub tag: u32,
    /// The view's number ([`view`]).
    pub id: u32,
    pub kind: u32,
    /// Buffer views: where the viewed bytes start in console memory, and how many there are.
    pub address: u64,
    pub bytes: u64,
}
const _: () = assert!(size_of::<Record>() == 32);

/// The record at `handle`, if ArcLab wrote it.
pub fn record_at(handle: u64) -> Option<Record> {
    if handle == 0 {
        return None;
    }
    // SAFETY: a descriptor handle the title passes: a record in one of its heaps.
    let record = unsafe { (handle as *const Record).read_unaligned() };
    (record.tag == TAG).then_some(record)
}

/// How many views of each kind have been made; the log describes the first few.
static MADE: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const DESCRIBED_VIEWS: u64 = 6;

/// Writes the record of `view` at `handle`.
fn put(handle: u64, view: View, bytes: u64) {
    if handle == 0 {
        return;
    }
    let kind = view.kind;
    let address = view.address;
    let made = MADE[kind as usize].fetch_add(1, Ordering::Relaxed);
    if made < DESCRIBED_VIEWS {
        tracing::info!(
            ?kind,
            handle = format_args!("{handle:#x}"),
            address = format_args!("{address:#x}"),
            resource = ?&view.resource[..4],
            desc = ?&view.desc[..12],
            "view"
        );
    }
    let id = number(view.clone());
    let record = Record {
        // The B580 slot translated shaders read the view at (`mirror.rs`).
        pool: crate::mirror::place(id, &view),
        tag: TAG,
        id,
        kind: kind as u32,
        address,
        bytes,
    };
    // SAFETY: the title's handle: room for a record (16 bytes for samplers).
    unsafe {
        if matches!(kind, ViewKind::Sampler | ViewKind::ConsoleSampler) {
            std::ptr::copy_nonoverlapping((&raw const record).cast::<u8>(), handle as *mut u8, 16);
        } else {
            (handle as *mut Record).write_unaligned(record);
        }
    }
}

/// The first `N` words at `desc`, zeros after them in 27; all zeros for null.
fn words<const N: usize>(desc: *const [u32; N]) -> [u32; 27] {
    let mut out = [0; 27];
    // SAFETY: the title's description, `N` words (null is none).
    if let Some(d) = unsafe { desc.as_ref() } {
        out[..N].copy_from_slice(d);
    }
    out
}

/// The view of `resource` (null for a null view) of `kind`, and a buffer's length.
fn of_resource(kind: ViewKind, resource: This, desc: [u32; 27], counter: This) -> (View, u64) {
    let r = resource::of(resource);
    let view = View {
        kind,
        address: r.map_or(0, |r| r.address),
        resource: r.map_or([0; 14], |r| r.desc.words()),
        desc,
        counter: resource::of(counter).map_or(0, |c| c.address),
    };
    let bytes = r
        .filter(|r| r.desc.dimension == resource::BUFFER)
        .map_or(0, |r| r.desc.width);
    (view, bytes)
}

/// Device method `CreateConstantBufferView(desc, handle)`: `(address, bytes)`.
pub extern "system" fn create_cbv(_device: This, desc: *const [u32; 4], handle: u64) {
    let desc = words(desc);
    let address = u64::from(desc[0]) | u64::from(desc[1]) << 32;
    let view = View {
        kind: ViewKind::Constant,
        address,
        resource: [0; 14],
        desc,
        counter: 0,
    };
    put(handle, view, u64::from(desc[2]));
}

/// Device method `CreateShaderResourceView(resource, desc, handle)`.
pub extern "system" fn create_srv(_device: This, resource: This, desc: *const [u32; 10], handle: u64) {
    let (view, bytes) = of_resource(ViewKind::Shader, resource, words(desc), std::ptr::null());
    put(handle, view, bytes);
}

/// Device method `CreateUnorderedAccessView(resource, counter, desc, handle)`.
pub extern "system" fn create_uav(
    _device: This,
    resource: This,
    counter: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    let (view, bytes) = of_resource(ViewKind::Unordered, resource, words(desc), counter);
    put(handle, view, bytes);
}

/// Device method `CreateRenderTargetView(resource, desc, handle)`.
pub extern "system" fn create_rtv(_device: This, resource: This, desc: *const [u32; 6], handle: u64) {
    let (view, _) = of_resource(ViewKind::Target, resource, words(desc), std::ptr::null());
    put(handle, view, 0);
}

/// Device method `CreateDepthStencilView(resource, desc, handle)`.
pub extern "system" fn create_dsv(_device: This, resource: This, desc: *const [u32; 6], handle: u64) {
    let (view, _) = of_resource(ViewKind::Depth, resource, words(desc), std::ptr::null());
    put(handle, view, 0);
}

/// Device method `CreateSampler(desc, handle)`.
pub extern "system" fn create_sampler(_device: This, desc: *const [u32; 13], handle: u64) {
    let view = View {
        kind: ViewKind::Sampler,
        address: 0,
        resource: [0; 14],
        desc: words(desc),
        counter: 0,
    };
    put(handle, view, 0);
}

/// The console's device method 0x1e8, `CreateSamplerX(desc, handle)`: a sampler of the
/// console's own description (27 words; the VIctory projects' notes).
pub extern "system" fn create_sampler_x(_device: This, desc: *const [u32; 27], handle: u64) {
    let view = View {
        kind: ViewKind::ConsoleSampler,
        address: 0,
        resource: [0; 14],
        desc: words(desc),
        counter: 0,
    };
    put(handle, view, 0);
}

/// A view of memory the title placed itself, without a resource object: the console's
/// device methods 0x230 (shader resource) and 0x238 (unordered access), `(resource desc,
/// view desc, handle)`. The view's description is the PC's (ten words), then the address of
/// the memory (the VIctory projects' notes).
fn placed(kind: ViewKind, resource: *const [u32; 14], desc: *const [u32; 16], handle: u64) {
    // SAFETY: the title's descriptions (null is refused).
    let (Some(&r), Some(_)) = (unsafe { (resource.as_ref(), desc.as_ref()) }) else {
        return;
    };
    let desc = words(desc);
    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    let bytes = if r[0] == resource::BUFFER {
        u64::from(r[4]) | u64::from(r[5]) << 32
    } else {
        0
    };
    let view = View {
        kind,
        address,
        resource: r,
        desc,
        counter: 0,
    };
    put(handle, view, bytes);
}

/// The console's device method 0x230.
pub extern "system" fn create_placed_srv(
    _device: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    placed(ViewKind::Shader, resource, desc, handle);
}

/// The console's device method 0x238.
pub extern "system" fn create_placed_uav(
    _device: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    placed(ViewKind::Unordered, resource, desc, handle);
}

/// Device method `CopyDescriptorsSimple(count, destination, source, kind)`: the records'
/// bytes, which carry everything about their views.
pub extern "system" fn copy_simple(_device: This, count: u32, dst: u64, src: u64, kind: u32) {
    let Some(step) = increment(kind) else {
        return;
    };
    if dst == 0 || src == 0 {
        return;
    }
    // SAFETY: both are runs of `count` records in the title's heaps.
    unsafe { std::ptr::copy(src as *const u8, dst as *mut u8, count as usize * step as usize) };
}

/// Device method `CopyDescriptors(destination ranges, their starts, their sizes, source
/// ranges, their starts, their sizes, kind)`: record by record, from the source ranges in
/// order into the destination ranges in order. A null size array means ranges of one.
#[allow(clippy::too_many_arguments)]
pub extern "system" fn copy(
    _device: This,
    dst_ranges: u32,
    dst_starts: *const u64,
    dst_sizes: *const u32,
    src_ranges: u32,
    src_starts: *const u64,
    src_sizes: *const u32,
    kind: u32,
) {
    let Some(step) = increment(kind).map(u64::from) else {
        return;
    };
    if dst_starts.is_null() || src_starts.is_null() || dst_ranges == 0 || src_ranges == 0 {
        return;
    }
    // SAFETY: the title passes its ranges: starts, and sizes unless null.
    let range = |starts: *const u64, sizes: *const u32, i: u32| unsafe {
        (
            *starts.add(i as usize),
            if sizes.is_null() {
                1
            } else {
                *sizes.add(i as usize)
            },
        )
    };
    let (mut d, mut s) = (0u32, 0u32);
    let (mut d_at, mut d_left) = range(dst_starts, dst_sizes, 0);
    let (mut s_at, mut s_left) = range(src_starts, src_sizes, 0);
    loop {
        while d_left == 0 {
            d += 1;
            if d >= dst_ranges {
                return;
            }
            (d_at, d_left) = range(dst_starts, dst_sizes, d);
        }
        while s_left == 0 {
            s += 1;
            if s >= src_ranges {
                return;
            }
            (s_at, s_left) = range(src_starts, src_sizes, s);
        }
        let n = d_left.min(s_left);
        let len = u64::from(n) * step;
        // SAFETY: `n` records in each range.
        unsafe { std::ptr::copy(s_at as *const u8, d_at as *mut u8, len as usize) };
        d_at += len;
        s_at += len;
        d_left -= n;
        s_left -= n;
    }
}

// The B580's render target and depth views.

/// B580 render target or depth views of the title's, in a CPU heap of ArcLab's: one for each
/// distinct view of the title's (by its number), made the first time a command uses it.
struct Targets {
    heap: ID3D12DescriptorHeap,
    start: usize,
    step: usize,
    used: u32,
    by_view: HashMap<u32, u32>,
}

// SAFETY: a D3D12 heap, used under the mutex.
unsafe impl Send for Targets {}

/// Render target views, depth views.
static TARGET_VIEWS: [Mutex<Option<Targets>>; 2] = [const { Mutex::new(None) }; 2];
/// Room for distinct render target and depth views (the title's own heaps have 4,096 and 2,048
/// records).
const TARGET_SLOTS: u32 = 4096;

/// The title's description words as a description.
pub(crate) fn resource_desc(words: &[u32; 14]) -> resource::ResourceDesc {
    // SAFETY: the 56-byte description, as the words it was taken as.
    unsafe { std::mem::transmute_copy(words) }
}

/// A B580 view of a title render target or depth texture, and the texture.
pub(crate) type HostTarget = (
    windows::Win32::Graphics::Direct3D12::D3D12_CPU_DESCRIPTOR_HANDLE,
    std::sync::Arc<crate::texture::HostTexture>,
);

/// The B580 render target view (`depth` false) or depth view for the title's record at
/// `handle`, and the B580 texture it views: `None` when the record is no such view of
/// ArcLab's or the texture has no B580 side.
pub(crate) fn host_target(handle: u64, depth: bool) -> Option<HostTarget> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DEPTH_STENCIL_VIEW_DESC, D3D12_DESCRIPTOR_HEAP_DESC,
        D3D12_DESCRIPTOR_HEAP_FLAG_NONE, D3D12_DESCRIPTOR_HEAP_TYPE_DSV, D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
        D3D12_DSV_DIMENSION_TEXTURE2D, D3D12_DSV_DIMENSION_TEXTURE2DARRAY, D3D12_RENDER_TARGET_VIEW_DESC,
        D3D12_RTV_DIMENSION_TEXTURE2D,
    };
    let record = record_at(handle)?;
    let wanted = if depth { ViewKind::Depth } else { ViewKind::Target };
    if record.kind != wanted as u32 {
        return None;
    }
    let view = view(record.id)?;
    let desc = resource_desc(&view.resource);
    let texture = crate::texture::of(view.address, &desc)?;
    let card = crate::adapter::host().ok()?;
    let kind = if depth {
        D3D12_DESCRIPTOR_HEAP_TYPE_DSV
    } else {
        D3D12_DESCRIPTOR_HEAP_TYPE_RTV
    };
    let mut slot_of = TARGET_VIEWS[usize::from(depth)]
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if slot_of.is_none() {
        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: kind,
            NumDescriptors: TARGET_SLOTS,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        };
        // SAFETY: plain D3D12 calls.
        let heap: ID3D12DescriptorHeap = unsafe { card.device.CreateDescriptorHeap(&heap_desc) }.ok()?;
        let start = unsafe { heap.GetCPUDescriptorHandleForHeapStart() }.ptr;
        let step = unsafe { card.device.GetDescriptorHandleIncrementSize(kind) } as usize;
        *slot_of = Some(Targets {
            heap,
            start,
            step,
            used: 0,
            by_view: HashMap::new(),
        });
    }
    let r = slot_of.as_mut()?;
    let slot = match r.by_view.get(&record.id) {
        Some(&slot) => slot,
        None => {
            if r.used >= TARGET_SLOTS {
                static TOLD: std::sync::Once = std::sync::Once::new();
                TOLD.call_once(|| tracing::warn!("more distinct target views than ArcLab has room for"));
                return None;
            }
            let slot = r.used;
            r.used += 1;
            let at = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: r.start + slot as usize * r.step,
            };
            let words: [u32; 6] = view.desc[..6].try_into().ok()?;
            let title_format = crate::pipeline::pc_format(desc.format);
            if depth {
                let d = if words != [0; 6] {
                    // SAFETY: the 24-byte description, as the words it was taken as.
                    let mut d: D3D12_DEPTH_STENCIL_VIEW_DESC = unsafe { std::mem::transmute(words) };
                    d.Format.0 = crate::pipeline::pc_format(d.Format.0 as u32) as i32;
                    d
                } else {
                    let mut d = D3D12_DEPTH_STENCIL_VIEW_DESC {
                        Format: texture.depth.unwrap_or(texture.format),
                        ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
                        ..Default::default()
                    };
                    if texture.array > 1 {
                        d.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2DARRAY;
                        d.Anonymous.Texture2DArray.ArraySize = u32::from(texture.array);
                    }
                    d
                };
                // SAFETY: a plain D3D12 call into our heap.
                unsafe { card.device.CreateDepthStencilView(&texture.texture, Some(&d), at) };
            } else {
                let rtv = if words != [0; 6] {
                    // SAFETY: the 24-byte description, as the words it was taken as.
                    let mut d: D3D12_RENDER_TARGET_VIEW_DESC = unsafe { std::mem::transmute(words) };
                    let f = crate::pipeline::pc_format(d.Format.0 as u32);
                    d.Format = if f == title_format || f == 0 {
                        crate::texture::view_format(texture.format)
                    } else {
                        windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(
                            crate::texture::target_format(f) as i32
                        )
                    };
                    Some(d)
                } else if crate::texture::view_format(texture.format) != texture.format {
                    Some(D3D12_RENDER_TARGET_VIEW_DESC {
                        Format: crate::texture::view_format(texture.format),
                        ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                        ..Default::default()
                    })
                } else {
                    None
                };
                // SAFETY: a plain D3D12 call into our heap.
                unsafe {
                    card.device.CreateRenderTargetView(
                        &texture.texture,
                        rtv.as_ref().map(|d| d as *const D3D12_RENDER_TARGET_VIEW_DESC),
                        at,
                    )
                };
            }
            r.by_view.insert(record.id, slot);
            slot
        }
    };
    let _ = &r.heap;
    Some((
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: r.start + slot as usize * r.step,
        },
        texture,
    ))
}
