//! Trace points in the title's code (`ARCLAB_TRACE`): for seeing when the title gets to a place,
//! on which thread and from where, without changing what it does there.
//!
//! `ARCLAB_TRACE` lists `offset[#hits][~ms]` from the image's base, comma-separated, each at the
//! first byte of an instruction (`#0`: every hit, written on the first 16 and then on powers of
//! two). That byte becomes `int3`. When a thread reaches it, the handler
//! writes a line to the live trace (the time, the thread, the caller at `[rsp]` and the first
//! four arguments' registers), puts the byte back and steps over the instruction with the trap
//! flag, then puts the `int3` back, until the point has been reached `hits` times (1 when not
//! given, at most 64). Threads that pass while the byte is back are not counted.
//!
//! `~ms` also holds the thread there for that long at each counted hit, at most 10 s: a lever
//! for experiments on the title's timing (it changes what the title does; the log says so).

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;

const INT3: u8 = 0xcc;
const TRAP_FLAG: u32 = 0x100;
/// `#0`: a point that stays, written to the live trace on its first 16 hits and then on every
/// hit whose number is a power of two (for code that runs every frame: whether and how often it
/// still runs, late in a run).
const UNBOUNDED: u32 = u32::MAX;
const BREAKPOINT: u32 = 0x8000_0003;
const SINGLE_STEP: u32 = 0x8000_0004;

struct Point {
    at: usize,
    offset: usize,
    original: u8,
    hits: u32,
    hold_ms: u32,
    reached: AtomicU32,
}

static POINTS: OnceLock<Vec<Point>> = OnceLock::new();
static IMAGE: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

thread_local! {
    /// The point this thread is stepping over, whose `int3` goes back after the step.
    static STEPPING: Cell<usize> = const { Cell::new(0) };
}

/// The points `text` asks for, as (offset, hits, hold in ms); what does not read as one is
/// left out.
pub fn points_from(text: &str) -> Vec<(usize, u32, u32)> {
    let number = |s: &str| -> Option<usize> {
        let s = s.trim();
        match s.strip_prefix("0x") {
            Some(hex) => usize::from_str_radix(hex, 16).ok(),
            None => s.parse().ok(),
        }
    };
    text.split(',')
        .filter_map(|item| {
            let (item, hold) = match item.split_once('~') {
                Some((rest, ms)) => (rest, number(ms)?),
                None => (item, 0),
            };
            let (offset, hits) = match item.split_once('#') {
                Some((o, h)) => (o, number(h)?),
                None => (item, 1),
            };
            let hits = match hits {
                0 => UNBOUNDED,
                n => n.clamp(1, 64) as u32,
            };
            Some((number(offset)?, hits, hold.min(10_000) as u32))
        })
        .collect()
}

/// Places the trace points `ARCLAB_TRACE` asks for.
///
/// # Safety
/// The image of `size` bytes at `base` is mapped and no thread runs its code yet.
pub unsafe fn apply(base: usize, size: usize) {
    let Ok(text) = std::env::var("ARCLAB_TRACE") else {
        return;
    };
    IMAGE[0].store(base, Ordering::Relaxed);
    IMAGE[1].store(size, Ordering::Relaxed);
    let mut points = Vec::new();
    for (offset, hits, hold_ms) in points_from(&text) {
        if offset >= size {
            tracing::warn!(
                offset = format_args!("{offset:#x}"),
                "a trace point outside the image"
            );
            continue;
        }
        let at = base + offset;
        // SAFETY: inside the mapped image (checked above).
        let original = unsafe { *(at as *const u8) };
        // SAFETY: the caller's promise; the byte is the image's.
        if original == INT3 || !unsafe { poke(at, INT3) } {
            tracing::warn!(offset = format_args!("{offset:#x}"), "a trace point not placed");
            continue;
        }
        points.push(Point {
            at,
            offset,
            original,
            hits,
            hold_ms,
            reached: AtomicU32::new(0),
        });
    }
    tracing::info!(
        points = points.len(),
        "trace points placed in the title's code (ARCLAB_TRACE)"
    );
    let _ = POINTS.set(points);
}

/// Writes `byte` at `at` in the title's code.
///
/// # Safety
/// `at` is the first byte of an instruction in the title's mapped image.
unsafe fn poke(at: usize, byte: u8) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut old = 0;
    // SAFETY: the caller's promise; the page is made writable for the write and put back.
    unsafe {
        if VirtualProtect(at as *const _, 1, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return false;
        }
        std::ptr::write_volatile(at as *mut u8, byte);
        VirtualProtect(at as *const _, 1, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as *const _, 1);
    }
    true
}

/// `address` as `title+offset` when it lies in the title's image.
fn place(address: usize) -> String {
    let (base, size) = (IMAGE[0].load(Ordering::Relaxed), IMAGE[1].load(Ordering::Relaxed));
    if (base..base + size).contains(&address) {
        format!("title+{:#x}", address - base)
    } else {
        format!("{address:#x}")
    }
}

/// A breakpoint at a trace point, or the step after one: handled, and the thread goes on as
/// if nothing happened, when this answers true.
///
/// # Safety
/// `context` is the thread's own, from its exception.
pub unsafe fn handle(code: u32, address: usize, context: &mut CONTEXT) -> bool {
    let Some(points) = POINTS.get() else {
        return false;
    };
    match code {
        BREAKPOINT => {
            let Some(p) = points.iter().find(|p| p.at == address) else {
                return false;
            };
            let n = p.reached.fetch_add(1, Ordering::Relaxed).saturating_add(1);
            let written = if p.hits == UNBOUNDED {
                n <= 16 || n.is_power_of_two()
            } else {
                n <= p.hits
            };
            if written {
                let caller = if context.Rsp == 0 {
                    0
                } else {
                    // SAFETY: the thread's own stack pointer, at the instruction the point is on.
                    unsafe { (context.Rsp as *const usize).read_unaligned() }
                };
                crate::live::line(&format!(
                    "trace title+{:#x} reached ({n} of {}) on thread {}, [rsp] {}, rcx={:#x} rdx={:#x} r8={:#x} r9={:#x}",
                    p.offset,
                    p.hits,
                    // SAFETY: no preconditions.
                    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() },
                    place(caller),
                    context.Rcx,
                    context.Rdx,
                    context.R8,
                    context.R9
                ));
                if p.hold_ms > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(u64::from(p.hold_ms)));
                    crate::live::line(&format!(
                        "trace title+{:#x}: the thread held there {} ms (ARCLAB_TRACE)",
                        p.offset, p.hold_ms
                    ));
                }
            }
            // SAFETY: the point's own byte, put back as the image had it.
            unsafe { poke(p.at, p.original) };
            context.Rip = p.at as u64;
            if n < p.hits {
                context.EFlags |= TRAP_FLAG;
                STEPPING.with(|s| s.set(p.at));
            }
            true
        }
        SINGLE_STEP => {
            let at = STEPPING.with(|s| s.replace(0));
            if at == 0 {
                return false;
            }
            if let Some(p) = points.iter().find(|p| p.at == at)
                && p.reached.load(Ordering::Relaxed) < p.hits
            {
                // SAFETY: the point's first byte, made `int3` again.
                unsafe { poke(p.at, INT3) };
            }
            context.EFlags &= !TRAP_FLAG;
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::points_from;

    #[test]
    fn points_read_as_written_and_damaged_ones_are_left_out() {
        assert_eq!(
            points_from("0x5589860#4, 0x1da5270,16#1000,0x1db2820#2~500,0x10~99999"),
            vec![
                (0x5589860, 4, 0),
                (0x1da5270, 1, 0),
                (16, 64, 0),
                (0x1db2820, 2, 500),
                (0x10, 1, 10_000)
            ]
        );
        assert_eq!(points_from("0x20#0"), vec![(0x20, super::UNBOUNDED, 0)]);
        assert!(points_from("").is_empty());
        assert!(points_from("zz,0x5589860#x,#4,0xq,0x10~,0x10~x").is_empty());
    }
}
