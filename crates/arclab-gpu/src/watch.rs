//! The card's progress, as the title sees it in memory.
//!
//! The title reads fence values, and values its lists write "when the work before is done",
//! straight from memory. ArcLab's queues run on the B580's own timeline, so one thread
//! watches the B580 fences that mark points of that timeline and, as the card gets past each
//! point, does on the processor what the console's GPU would have done there: it writes the
//! values the lists asked for, in the order they were asked, and moves the fences' values in
//! memory. It sleeps on one event, which every watched B580 fence sets when it reaches its
//! value, so it costs nothing while the card works.

use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::{ID3D12CommandQueue, ID3D12Fence};
use windows::Win32::System::Performance::QueryPerformanceCounter;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

use crate::object::This;

/// A value a list writes when the work before it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value {
    Plain(u64),
    /// The GPU's timestamp then (the queue's ticks, at its timestamp frequency).
    GpuTime,
    /// The processor's timestamp then (`QueryPerformanceCounter`).
    SystemTime,
}

/// A write of 4 or 8 bytes at an address of the title's memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Write {
    pub address: u64,
    pub value: Value,
    pub bytes: u8,
}

/// What to do once a B580 fence reaches a value.
pub enum Then {
    /// Move a title fence's value in memory (the fence, counted while watched).
    Fence(This),
    /// Do the writes, in order; the queue tells the GPU's time.
    Writes(Vec<Write>, ID3D12CommandQueue),
}

struct Item {
    fence: ID3D12Fence,
    value: u64,
    then: Then,
}

// SAFETY: D3D12 fences and queues are free-threaded; title fences are counted.
unsafe impl Send for Item {}

static ITEMS: Mutex<Vec<Item>> = Mutex::new(Vec::new());
/// The event every watched fence sets, as an integer.
static EVENT: OnceLock<usize> = OnceLock::new();

fn event() -> HANDLE {
    let at = *EVENT.get_or_init(|| {
        // SAFETY: a plain auto-reset event, unnamed.
        let event = unsafe { CreateEventW(None, false, false, windows::core::PCWSTR::null()) }
            .map_or(0, |h| h.0 as usize);
        if event != 0 {
            let started = std::thread::Builder::new()
                .name("arclab-gpu-watch".into())
                .spawn(watch);
            if let Err(e) = started {
                tracing::error!(error = %e, "no thread to watch the card's progress");
            }
        }
        event
    });
    HANDLE(at as *mut _)
}

/// Does `then` once `fence` reaches `value` (at once if it has).
pub fn when(fence: ID3D12Fence, value: u64, then: Then) {
    if let Then::Fence(f) = &then {
        crate::object::add_ref(*f);
    }
    let event = event();
    let mut items = ITEMS.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: a plain D3D12 call; the event outlives the process's fences.
    if let Err(e) = unsafe { fence.SetEventOnCompletion(value, event) } {
        tracing::warn!(error = %e, value, "the B580 will not tell when a fence gets there");
    }
    items.push(Item { fence, value, then });
}

/// Where the card's timeline gets to a value `wait` is waiting for: the B580 fence and value
/// after which a pending write (the oldest that does) puts at its address a value that meets
/// it. The data the work before that write made is in memory by then, which is what a list that
/// waits for the value needs.
pub fn writer_of(wait: &crate::list::MemoryWait) -> Option<(ID3D12Fence, u64)> {
    let items = ITEMS.lock().unwrap_or_else(|e| e.into_inner());
    items.iter().find_map(|item| match &item.then {
        Then::Writes(writes, _) => writes
            .iter()
            .any(|w| w.address == wait.address && matches!(w.value, Value::Plain(v) if wait.met_by(v)))
            .then(|| (item.fence.clone(), item.value)),
        Then::Fence(_) => None,
    })
}

/// The thread: on every wake, what has been reached is done, oldest first.
fn watch() {
    let event = HANDLE(*EVENT.get().unwrap_or(&0) as *mut _);
    loop {
        // SAFETY: the event made for this thread.
        unsafe { WaitForSingleObject(event, INFINITE) };
        let reached: Vec<Item> = {
            let mut items = ITEMS.lock().unwrap_or_else(|e| e.into_inner());
            let mut reached = Vec::new();
            let mut i = 0;
            while i < items.len() {
                // SAFETY: a plain D3D12 call.
                if unsafe { items[i].fence.GetCompletedValue() } >= items[i].value {
                    reached.push(items.remove(i));
                } else {
                    i += 1;
                }
            }
            reached
        };
        for item in reached {
            match item.then {
                Then::Fence(f) => {
                    crate::fence::reached(f, item.value);
                    crate::object::release_boxed::<crate::fence::Fence>(f);
                }
                Then::Writes(writes, queue) => {
                    for w in writes {
                        write(w, &queue);
                    }
                }
            }
        }
    }
}

/// Does one write in the title's memory.
fn write(w: Write, queue: &ID3D12CommandQueue) {
    let value = match w.value {
        Value::Plain(v) => v,
        Value::GpuTime => {
            let (mut gpu, mut cpu) = (0u64, 0u64);
            // SAFETY: a plain D3D12 call into our two values.
            if unsafe { queue.GetClockCalibration(&mut gpu, &mut cpu) }.is_err() {
                return;
            }
            gpu
        }
        Value::SystemTime => {
            let mut now = 0i64;
            // SAFETY: a plain call into our value.
            let _ = unsafe { QueryPerformanceCounter(&mut now) };
            now as u64
        }
    };
    // SAFETY: the title's own address for the value, as its list named it.
    unsafe {
        match w.bytes {
            4 => (w.address as *mut u32).write_volatile(value as u32),
            _ => (w.address as *mut u64).write_volatile(value),
        }
    }
    crate::fence::list_wrote(w.address, value);
}
