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
//! A title list records from a title allocator, as on PC, so its B580 list records from the
//! B580 allocator behind it (`allocator.rs`).

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_RENDER_TARGET;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE, ID3D12CommandList, ID3D12DeviceChild, ID3D12GraphicsCommandList,
    ID3D12GraphicsCommandList1, ID3D12GraphicsCommandList2, ID3D12GraphicsCommandList3,
    ID3D12GraphicsCommandList4, ID3D12PipelineState,
};
use windows::core::Interface;

use std::sync::Mutex;

use crate::object::{
    self, BASE_IIDS, E_FAIL, E_INVALIDARG, HRESULT, Iid, LIST, Object, S_OK, Table, This, guid, iid_of,
    missing_table,
};
use crate::{adapter, allocator, device};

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
    /// The B580 list the title's calls record into.
    pub(crate) host: ID3D12GraphicsCommandList,
    /// What the recording asks of memory, since the last reset.
    recorded: Mutex<Recorded>,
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
    pub(crate) fn recorded(&self) -> std::sync::MutexGuard<'_, Recorded> {
        self.recorded.lock().unwrap_or_else(|e| e.into_inner())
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

/// A pipeline ArcLab cannot give the B580 yet: none until pipelines are written.
fn host_pipeline(pipeline: This) -> Option<ID3D12PipelineState> {
    if !pipeline.is_null() {
        tracing::warn!(
            pipeline = format_args!("{:#x}", pipeline as usize),
            "a list's first pipeline, which ArcLab cannot set yet"
        );
    }
    None
}

/// A new list of type `kind`, open, recording from `allocator`.
fn make(kind: u32, allocator: This, pipeline: This, iid: *const Iid, out: *mut This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    let Ok(card) = adapter::host() else {
        return E_FAIL;
    };
    let from = allocator::of(allocator);
    let first = host_pipeline(pipeline);
    // SAFETY: a plain D3D12 call; lists start open, as the title's do.
    let host = match unsafe {
        card.device.CreateCommandList::<_, _, ID3D12GraphicsCommandList>(
            0,
            D3D12_COMMAND_LIST_TYPE(kind as i32),
            &from.host,
            first.as_ref(),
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
        host,
        recorded: Mutex::new(Recorded::default()),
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

/// `Close`.
extern "system" fn close(this: This) -> HRESULT {
    // SAFETY: a plain D3D12 call.
    match unsafe { list(this).host.Close() } {
        Ok(()) => S_OK,
        Err(e) => {
            tracing::warn!(error = %e, "the B580 did not close a command list");
            e.code().0
        }
    }
}

/// `Reset(allocator, pipeline)`: the list records again, from `allocator`.
extern "system" fn reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    let first = host_pipeline(pipeline);
    let l = list(this);
    *l.recorded() = Recorded::default();
    // SAFETY: a plain D3D12 call.
    match unsafe { l.host.Reset(&allocator::of(allocator).host, first.as_ref()) } {
        Ok(()) => S_OK,
        Err(e) => {
            tracing::warn!(error = %e, "the B580 did not reset a command list");
            e.code().0
        }
    }
}

/// `ClearRenderTargetView(view, colour, rect count, rects)`: on the view's B580 texture.
extern "system" fn clear_rtv(this: This, rtv: u64, colour: *const [f32; 4], count: u32, rects: *const RECT) {
    let Some((handle, texture)) = crate::descriptor::host_rtv(rtv) else {
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| tracing::warn!("a clear of a render target view with no B580 side"));
        return;
    };
    // SAFETY: the title's colour (null is taken as black).
    let colour = unsafe { colour.as_ref() }.copied().unwrap_or([0.0; 4]);
    static SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8 {
        tracing::info!(
            ?colour,
            width = texture.width,
            height = texture.height,
            format = texture.format.0,
            "a render target cleared on the B580"
        );
    }
    let l = list(this);
    texture.to_state(&l.host, D3D12_RESOURCE_STATE_RENDER_TARGET);
    let rects = (count > 0 && !rects.is_null())
        // SAFETY: the title passes `count` rectangles.
        .then(|| unsafe { std::slice::from_raw_parts(rects, count as usize) });
    // SAFETY: a plain D3D12 call on the list's B580 list.
    unsafe { l.host.ClearRenderTargetView(handle, &colour, rects) };
}

/// The console's list method 0x490, the enhanced barriers `(group count, groups)`: they name
/// the console's layouts; ArcLab moves its B580 textures to the state each of its own uses
/// needs, so they are not followed.
extern "system" fn barrier_groups(_this: This, _count: u32, _groups: *const u8) {}

/// The console's list method 0x458, `ResetX(allocator, pipeline, flags)`: a reset whose flags
/// only tune the console's command memory (the VIctory projects' notes). The title asserts
/// that it succeeds.
extern "system" fn reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    reset(this, allocator, pipeline)
}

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
    t.0[71] = write32 as *const (); // 0x238
    t.0[72] = write64 as *const (); // 0x240
    t.0[73] = wait32 as *const (); // 0x248
    t.0[74] = wait64 as *const (); // 0x250
    t.0[52] = clear_rtv as *const (); // 0x1a0
    t.0[139] = reset_x as *const (); // 0x458
    t.0[146] = barrier_groups as *const (); // 0x490
    t
};
