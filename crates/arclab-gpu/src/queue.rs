//! Command queues: each of the title's queues is a queue of the same type on the B580.
//!
//! The title's queues have the layout that goes with `ID3D12Device11`, the device it creates:
//! the PC's methods up to `EndEvent`, then two more, so that `Signal` and everything after it
//! sits two slots later than on PC, then the console's own methods (the VIctory projects'
//! notes; the names are in `names.rs`). The title reads a queue's type right after the
//! object header.
//!
//! Every console queue gets its own B580 queue of the same type, so the title's direct,
//! compute and copy work stays apart as the title planned it. Whether the B580 runs the
//! title's compute work faster on a queue of its own or on the direct queue is for
//! milestone 6 to measure.

use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAG_NONE,
    D3D12_COMMAND_QUEUE_PRIORITY_HIGH, D3D12_COMMAND_QUEUE_PRIORITY_NORMAL, D3D12_FENCE_FLAG_NONE,
    ID3D12CommandList, ID3D12CommandQueue, ID3D12Fence,
};
use windows::core::Interface;

use crate::adapter;
use crate::object::{
    self, E_FAIL, E_INVALIDARG, HRESULT, Iid, Object, PAGEABLE_IIDS, QUEUE, Table, This, iid_of,
    missing_table,
};

/// `ID3D12CommandQueue`.
const QUEUE_IID: Iid = iid_of(ID3D12CommandQueue::IID);

fn answers(iid: &Iid) -> bool {
    *iid == QUEUE_IID || PAGEABLE_IIDS.contains(iid)
}

/// `D3D12_COMMAND_QUEUE_DESC`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct QueueDesc {
    pub kind: u32,
    pub priority: i32,
    pub flags: u32,
    pub nodes: u32,
}

/// A console queue.
#[repr(C)]
pub struct Queue {
    object: Object,
    /// The type of the lists it runs; the title reads it here.
    kind: u32,
    desc: QueueDesc,
    /// The B580 queue that runs them.
    host: ID3D12CommandQueue,
    /// A B580 fence of ArcLab's that marks how far the card has run this queue's
    /// submissions, and the last mark set.
    progress: ID3D12Fence,
    marks: AtomicU64,
}
const _: () = assert!(std::mem::offset_of!(Queue, kind) == 0x10);

/// The name of a `D3D12_COMMAND_LIST_TYPE`.
fn kind_name(kind: u32) -> &'static str {
    match kind {
        0 => "direct",
        1 => "bundle",
        2 => "compute",
        3 => "copy",
        4 => "video decode",
        5 => "video process",
        6 => "video encode",
        _ => "unknown",
    }
}

/// The console's queue description: an engine or pipe and a queue on it in place of the PC's
/// priority and nodes (the VIctory projects' notes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct QueueDescX {
    pub kind: u32,
    pub flags: u32,
    pub engine_or_pipe: u32,
    pub queue: u32,
}

/// Device method `CreateCommandQueue(desc, iid, out)`.
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn create(
    _device: This,
    desc: *const QueueDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title's description (null is refused).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    make(desc, iid, out)
}

/// The console's device method `CreateCommandQueueX(desc, iid, out)`: a queue on an engine
/// or pipe the title picks. The B580's driver places its queues itself, so the queue is made
/// as `CreateCommandQueue` makes one of the same type; the title's choice is in the log.
///
/// # Safety
/// Called by title code with its own pointers.
pub unsafe extern "system" fn create_x(
    _device: This,
    desc: *const QueueDescX,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title's description (null is refused).
    let Some(&x) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::info!(
        kind = kind_name(x.kind),
        flags = format_args!("{:#x}", x.flags),
        engine_or_pipe = x.engine_or_pipe,
        queue = x.queue,
        "console command queue"
    );
    let desc = QueueDesc {
        kind: x.kind,
        priority: 0,
        flags: x.flags,
        nodes: 1,
    };
    make(desc, iid, out)
}

fn make(desc: QueueDesc, iid: *const Iid, out: *mut This) -> HRESULT {
    let Ok(card) = adapter::host() else {
        return E_FAIL;
    };
    // SAFETY: a plain D3D12 call.
    let progress = match unsafe { card.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) } {
        Ok(f) => f,
        Err(e) => return e.code().0,
    };
    // The B580's queues take the PC's two priorities and no console flags; the title's are in
    // the log.
    let priority = if desc.priority >= D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0 {
        D3D12_COMMAND_QUEUE_PRIORITY_HIGH
    } else {
        D3D12_COMMAND_QUEUE_PRIORITY_NORMAL
    };
    let pc = D3D12_COMMAND_QUEUE_DESC {
        Type: D3D12_COMMAND_LIST_TYPE(desc.kind as i32),
        Priority: priority.0,
        Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
        NodeMask: 0,
    };
    // SAFETY: a plain D3D12 call with a valid description.
    let host = match unsafe { card.device.CreateCommandQueue::<ID3D12CommandQueue>(&pc) } {
        Ok(queue) => queue,
        Err(e) => {
            tracing::error!(?desc, error = %e, "the B580 made no queue for the title's");
            return e.code().0;
        }
    };
    tracing::info!(
        kind = kind_name(desc.kind),
        priority = desc.priority,
        flags = format_args!("{:#x}", desc.flags),
        nodes = desc.nodes,
        "command queue"
    );
    let queue = Box::new(Queue {
        object: Object::new(&FUNCTIONS),
        kind: desc.kind,
        desc,
        host,
        progress,
        marks: AtomicU64::new(0),
    });
    crate::stall::queue_made(kind_name(queue.kind), &raw const *queue as usize, &queue.progress);
    object::hand_out(QUEUE, queue, iid, out, answers)
}

/// Whether lists' waits for values other lists write are held on the card
/// (`ARCLAB_HOLD_WAITS=0`: not, as before). For measuring: run scene15 (ray tracing off) found
/// two compute queues stopped at one mark, one held for the other's later mark, the other with
/// no wait and its lists not begun, and the card removed as hung 13 s later.
fn holding_waits() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("ARCLAB_HOLD_WAITS").map_or(true, |v| v != "0");
        tracing::info!(on, "lists' waits for values other lists write, held on the card");
        on
    })
}

/// The unmet memory waits seen at submission, for the log.
static UNMET: AtomicU64 = AtomicU64::new(0);
/// Lists' waits for values in memory held on the card.
static HELD: AtomicU64 = AtomicU64::new(0);

/// Runs the title's `lists` on the B580 queue: their B580 lists, in order, then a mark of the
/// queue's progress after them if they asked for values written when their work is done
/// (`watch.rs` writes them when the card gets past the mark).
///
/// The lists' waits for values in memory are only looked at, for now: one not met is in the
/// log, and the lists run anyway. (Measured first: who writes those values, and when. A
/// queue that holds work behind such a wait, or a list cut at its waits, follows from that.)
fn submit(this: This, lists: &[This]) {
    let q = queue(this);
    let mut run: Vec<Option<ID3D12CommandList>> = Vec::with_capacity(lists.len());
    let mut writes = Vec::new();
    // Points of the card's timeline the lists wait for (fence, value), held on the card.
    let mut holds: Vec<(ID3D12Fence, u64)> = Vec::new();
    for &l in lists {
        let Some(list) = crate::list::of(l) else { continue };
        // The B580 list this submission runs: a new recording's own, taken from the title's
        // list, which gets a fresh one for its next reset (`list.rs`, `HostList`).
        let host = list.take_for_run();
        let recorded = list.recorded();
        for wait in recorded.waits.iter().filter(|w| !w.met()) {
            // A value another list writes when its work is done: this queue waits on the card
            // for the point where that write happens, so the work that made the data is done.
            if holding_waits()
                && let Some(point) = crate::watch::writer_of(wait)
            {
                let n = HELD.fetch_add(1, Ordering::Relaxed) + 1;
                if n <= 8 || n.is_power_of_two() {
                    tracing::info!(
                        n,
                        kind = kind_name(q.kind),
                        address = format_args!("{:#x}", wait.address),
                        reference = wait.reference,
                        "a list's wait for a value in memory held on the card"
                    );
                }
                holds.push(point);
                continue;
            }
            let n = UNMET.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(
                    n,
                    kind = kind_name(q.kind),
                    address = format_args!("{:#x}", wait.address),
                    comparison = wait.comparison,
                    reference = wait.reference,
                    "a list waits for a value memory does not hold yet, and no write of it is pending"
                );
            }
        }
        writes.extend(recorded.writes.iter().copied());
        drop(recorded);
        run.push(host.cast::<ID3D12CommandList>().ok());
    }
    // Textures retired since: their views become null views now, and the ones the card is done
    // with go (`texture.rs`).
    crate::mirror::retire_pending();
    crate::texture::release_done();
    // The textures the title filled since, ahead of its lists (`upload.rs`).
    crate::upload::refresh(&q.host);
    // The waits for values other lists write, on the card.
    for (fence, value) in &holds {
        crate::stall::waits(
            Some(this as usize),
            q.marks.load(Ordering::Acquire),
            fence,
            *value,
            None,
            "a queue's mark, where a value a list waits for is written",
        );
        // SAFETY: a plain D3D12 call with a live fence of ArcLab's.
        if let Err(e) = unsafe { q.host.Wait(fence, *value) } {
            tracing::warn!(error = %e, "the B580 queue took no wait for a value in memory");
        }
    }
    // SAFETY: plain D3D12 calls with the title's closed lists.
    unsafe { q.host.ExecuteCommandLists(&run) };
    // (a removal is in the log once, with what the runtime recorded about it)
    let _ = crate::adapter::removed();
    // A mark of the queue's progress after every submission: each list remembers it, for
    // running it again, and the values the lists write follow it.
    let mark = q.marks.fetch_add(1, Ordering::AcqRel) + 1;
    // SAFETY: as above.
    match unsafe { q.host.Signal(&q.progress, mark) } {
        Ok(()) => {
            note_mark(&q.progress, mark);
            crate::stall::marked(this as usize, mark);
            for list in lists.iter().filter_map(|&l| crate::list::of(l)) {
                list.ran_until(&q.progress, mark);
            }
            if !writes.is_empty() {
                crate::watch::when(
                    q.progress.clone(),
                    mark,
                    crate::watch::Then::Writes(writes, q.host.clone()),
                );
            }
        }
        Err(e) => tracing::warn!(error = %e, "the B580 queue took no progress mark"),
    }
}

/// Where the card's queues are: each queue's progress fence and a mark on it. Once the card has
/// passed them all, what was submitted before they were taken has run.
pub(crate) struct Points(Vec<(ID3D12Fence, u64)>);

// SAFETY: D3D12 fences are free-threaded.
unsafe impl Send for Points {}

impl Points {
    /// One point: `fence` at `value`.
    pub(crate) fn at(fence: &ID3D12Fence, value: u64) -> Points {
        Points(vec![(fence.clone(), value)])
    }

    /// Whether the card has passed every mark.
    pub(crate) fn passed(&self) -> bool {
        // SAFETY: plain D3D12 calls on live fences.
        self.0
            .iter()
            .all(|(fence, mark)| unsafe { fence.GetCompletedValue() } >= *mark)
    }
}

/// Every queue's progress fence with its last mark.
static MARKS: std::sync::Mutex<Points> = std::sync::Mutex::new(Points(Vec::new()));

fn note_mark(fence: &ID3D12Fence, mark: u64) {
    let mut marks = MARKS.lock().unwrap_or_else(|e| e.into_inner());
    match marks.0.iter_mut().find(|(f, _)| f == fence) {
        Some(entry) => entry.1 = entry.1.max(mark),
        None => marks.0.push((fence.clone(), mark)),
    }
}

/// Where every queue's submissions so far end: [`Points::passed`] once they have all run.
pub(crate) fn submitted() -> Points {
    Points(MARKS.lock().unwrap_or_else(|e| e.into_inner()).0.clone())
}

/// A run of destination pages in a page mapping copy: how they are mapped (0: the pool's pages
/// from `start` on; 1: the pool's page `start` for each; 2: no page; 3: as they are) and how
/// many (the VIctory projects' notes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PageRange {
    kind: u32,
    start: u32,
    count: u32,
}

/// The ranges mapped from a destination address on.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PageBatch {
    destination: u64,
    count: u32,
    ranges: *const PageRange,
}

/// Pages mapped by page mapping copies, and pages that could not be.
static PAGE_COPIES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The console's queue method 0xf8, `CopyPageMappingsBatchX(count, batches, pool, pool pages,
/// flags)` (the VIctory projects' notes): pages of a pool (title memory the title mapped physical
/// pages into) seen at the batches' addresses as well. The title builds the memory of what it
/// streams in this way (textures, and the buffers its loading screen draws from: without it,
/// 16,384 draws read memory that was never mapped). Done at once, by the memory service, as the
/// title calls it after the work before has run.
extern "system" fn copy_page_mappings(
    _this: This,
    count: u32,
    batches: *const PageBatch,
    pool: u64,
    pool_pages: u32,
    _flags: u32,
) -> HRESULT {
    use arclab_system::xmem::{PAGE, alias_pages, unmap_pages};
    if batches.is_null() && count > 0 {
        return E_INVALIDARG;
    }
    let batches: &[PageBatch] = if count == 0 {
        &[]
    } else {
        // SAFETY: the title passes `count` batches.
        unsafe { std::slice::from_raw_parts(batches, count as usize) }
    };
    let (mut mapped, mut failed) = (0u64, 0u64);
    for b in batches {
        if b.ranges.is_null() {
            continue;
        }
        // SAFETY: each batch holds `count` ranges.
        let ranges = unsafe { std::slice::from_raw_parts(b.ranges, b.count as usize) };
        let mut at = b.destination as usize;
        for r in ranges {
            let pages = r.count as usize;
            let inside = |n: u32| r.start.checked_add(n).is_some_and(|end| end <= pool_pages);
            let page = |i: u32| pool as usize + (r.start + i) as usize * PAGE;
            // SAFETY: title memory the title hands over for remapping now.
            let ok = unsafe {
                match r.kind {
                    0 if inside(r.count) => alias_pages(at, &(0..r.count).map(page).collect::<Vec<_>>()),
                    1 if inside(1) => alias_pages(at, &vec![page(0); pages]),
                    2 => unmap_pages(at, pages),
                    3 => true,
                    _ => false,
                }
            };
            if r.kind != 3 {
                if ok {
                    mapped += pages as u64;
                } else {
                    failed += pages as u64;
                }
            }
            at += pages * PAGE;
        }
    }
    let total = PAGE_COPIES[0].fetch_add(mapped, Ordering::Relaxed) + mapped;
    let total_failed = PAGE_COPIES[1].fetch_add(failed, Ordering::Relaxed) + failed;
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let n = CALLS.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() || failed > 0 && total_failed == failed {
        tracing::info!(
            n,
            batches = count,
            pool = format_args!("{pool:#x}"),
            pool_pages,
            pages = mapped,
            failed,
            total_pages = total,
            total_failed,
            "page mapping copies done"
        );
    }
    object::S_OK
}

/// `ExecuteCommandLists(count, lists)`.
extern "system" fn execute(this: This, count: u32, lists: *const This) {
    if lists.is_null() || count == 0 {
        return;
    }
    // SAFETY: the title passes `count` lists.
    submit(this, unsafe { std::slice::from_raw_parts(lists, count as usize) });
}

/// The console's queue method 0x118: `(count, lists, frame token, flags)`, a submission that
/// belongs to a frame (the VIctory projects' notes).
extern "system" fn execute_x(this: This, count: u32, lists: *const This, token: u64, flags: u32) {
    static TOLD: std::sync::Once = std::sync::Once::new();
    TOLD.call_once(|| {
        tracing::info!(
            count,
            token,
            flags = format_args!("{flags:#x}"),
            "first submission with a frame token"
        )
    });
    execute(this, count, lists);
}

/// The start of a present plane: its frame token, then its resources (the VIctory projects'
/// notes; the retail call adds rectangles, a colour space and options after them).
#[repr(C)]
pub struct Plane {
    pub token: u64,
    pub count: u32,
    pub resources: *const This,
}

/// The bytes from one present plane's description to the next: the retail call's (the prefix
/// above, two pointers to rectangles, a colour space and seven option words; the VIctory
/// projects' notes). Read at the prefix's 24 bytes, the second plane came out as nonsense.
const PLANE_STRIDE: usize = 72;

/// The first resource of present plane `k` of `planes`, if it lists one.
fn plane_resource(plane: *const Plane, planes: u32, k: u32) -> Option<This> {
    if plane.is_null() || k >= planes {
        return None;
    }
    // SAFETY: the title passes `planes` plane descriptions, `PLANE_STRIDE` bytes apart.
    let p = unsafe { &*plane.cast::<u8>().add(k as usize * PLANE_STRIDE).cast::<Plane>() };
    if p.count == 0 || p.resources.is_null() {
        return None;
    }
    // SAFETY: the plane lists `count` resources.
    Some(unsafe { *p.resources })
}

/// The title's presents so far: its frames, as far as the card's work goes.
static PRESENTS: AtomicU64 = AtomicU64::new(0);

/// The title's presents so far.
pub(crate) fn presents() -> u64 {
    PRESENTS.load(Ordering::Relaxed)
}

/// The console's queue method 0x100, `PresentX(planes, plane parameters, parameters)`: the
/// first plane's first resource is shown in the title's window (`present.rs`), and the
/// second plane's (the interface) over it.
extern "system" fn present(this: This, planes: u32, plane: *const Plane, _parameters: *const u8) -> HRESULT {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
    let shown = plane_resource(plane, planes, 0)
        .and_then(crate::resource::of)
        .and_then(|r| crate::texture::of(r.address, &r.desc).map(|t| (r, t)));
    let over = plane_resource(plane, planes, 1)
        .and_then(crate::resource::of)
        .and_then(|r| crate::texture::of(r.address, &r.desc));
    static DESCRIBED: std::sync::Once = std::sync::Once::new();
    DESCRIBED.call_once(|| {
        if let Some(o) = &over {
            tracing::info!(
                planes,
                width = o.width,
                height = o.height,
                format = o.format.0,
                "the title's second plane"
            );
        }
    });
    static TOLD: std::sync::Once = std::sync::Once::new();
    TOLD.call_once(|| match &shown {
        Some((r, t)) => tracing::info!(
            planes,
            address = format_args!("{:#x}", r.address),
            width = t.width,
            height = t.height,
            format = t.format.0,
            "the first frame presented"
        ),
        None => tracing::warn!(planes, "a present with no texture to show"),
    });
    if let Some((_, texture)) = shown {
        crate::present::show(&queue(this).host, &texture, over.as_deref());
    }
    object::S_OK
}

/// `Signal(fence, value)`: the B580 queue signals the B580 fence when it gets there, and the
/// value in memory follows.
extern "system" fn signal(this: This, fence: This, value: u64) -> HRESULT {
    let Some(f) = crate::fence::of(fence) else {
        return E_INVALIDARG;
    };
    // SAFETY: a plain D3D12 call.
    match unsafe { queue(this).host.Signal(&f.host, value) } {
        Ok(()) => {
            crate::watch::when(f.host.clone(), value, crate::watch::Then::Fence(fence));
            object::S_OK
        }
        Err(e) => e.code().0,
    }
}

/// `Wait(fence, value)`: the B580 queue waits for the B580 fence, on the card.
extern "system" fn wait(this: This, fence: This, value: u64) -> HRESULT {
    let Some(f) = crate::fence::of(fence) else {
        return E_INVALIDARG;
    };
    crate::stall::waits(
        Some(this as usize),
        queue(this).marks.load(Ordering::Acquire),
        &f.host,
        value,
        Some(fence),
        "a title fence",
    );
    // SAFETY: a plain D3D12 call.
    match unsafe { queue(this).host.Wait(&f.host, value) } {
        Ok(()) => object::S_OK,
        Err(e) => e.code().0,
    }
}

extern "system" fn query_interface(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(QUEUE, this, iid, out, answers)
}

extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Queue>(this)
}

fn queue<'a>(this: This) -> &'a Queue {
    // SAFETY: called from queue methods only, with a queue.
    unsafe { &*this.cast::<Queue>() }
}

/// `GetTimestampFrequency(out)`: the B580 queue's own, since the title's timestamps will be
/// the B580's (the title times its frames by them).
extern "system" fn timestamp_frequency(this: This, out: *mut u64) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a plain D3D12 call.
    match unsafe { queue(this).host.GetTimestampFrequency() } {
        Ok(hz) => {
            static TOLD: std::sync::Once = std::sync::Once::new();
            TOLD.call_once(|| tracing::info!(hz, "timestamp frequency of the B580's queues"));
            // SAFETY: checked non-null; the title's room for the value.
            unsafe { out.write(hz) };
            object::S_OK
        }
        Err(e) => e.code().0,
    }
}

/// The queue's table: what ArcLab has written, then [`object::missing`] everywhere else.
/// Slots from `Signal` on are those of the layout that goes with `ID3D12Device11`.
static FUNCTIONS: Table = {
    let mut t = missing_table!(QUEUE);
    t.0[0] = query_interface as *const ();
    t.0[1] = object::add_ref as *const ();
    t.0[2] = release as *const ();
    t.0[6] = crate::object::set_name as *const ();
    t.0[7] = crate::device::parent as *const ();
    t.0[10] = execute as *const (); // 0x50
    t.0[16] = signal as *const (); // 0x80
    t.0[17] = wait as *const (); // 0x88
    t.0[18] = timestamp_frequency as *const (); // 0x90
    t.0[31] = copy_page_mappings as *const (); // 0xf8
    t.0[32] = present as *const (); // 0x100
    t.0[35] = execute_x as *const (); // 0x118
    t
};
