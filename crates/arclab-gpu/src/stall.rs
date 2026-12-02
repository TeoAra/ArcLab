//! When the card stops moving: a thread looks once a second at how far each B580 queue has run
//! its submissions. When a queue has work left but has not moved for seconds, it logs the queue
//! and the waits ArcLab put on that queue's timeline, with how far each wait's fence has got
//! and, for the title's fences, the value in memory. The processor's waits on the title's fences
//! that last as long are logged too.
//!
//! A queue held by a wait is not hung for the PC's runtime (the card is idle, not busy), so the
//! device is not removed: without this, the title's own watchdog is the only sign.

use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::ID3D12Fence;

use crate::object::This;

/// A queue that has not moved for this long, with work left, is logged (and again at twice
/// as long, and so on).
const STILL: Duration = Duration::from_secs(3);

struct Queue {
    name: &'static str,
    /// The title's queue (its address), to tell its waits.
    id: usize,
    progress: ID3D12Fence,
    /// The last mark set after a submission.
    last_mark: u64,
    /// The mark the card had passed when last looked at, and since when.
    completed: u64,
    since: Instant,
    told: u32,
}

/// A wait ArcLab put on the card's or the processor's timeline.
struct Wait {
    /// The title's queue that waits (its address); none for the processor.
    queue: Option<usize>,
    /// The queue's last mark when the wait was put on it: the queue stops after that mark.
    after_mark: u64,
    fence: ID3D12Fence,
    value: u64,
    /// The title's fence it is, held while the wait is: its value in memory is logged.
    title_fence: Option<This>,
    /// What the fence is, for the log.
    what: &'static str,
    since: Instant,
    told: u32,
}

// SAFETY: D3D12 fences are free-threaded; the title's fences are counted while held here.
unsafe impl Send for Queue {}
// SAFETY: as above.
unsafe impl Send for Wait {}

struct State {
    queues: Vec<Queue>,
    waits: Vec<Wait>,
}

static STATE: Mutex<State> = Mutex::new(State {
    queues: Vec::new(),
    waits: Vec::new(),
});

fn state() -> std::sync::MutexGuard<'static, State> {
    static WATCH: Once = Once::new();
    WATCH.call_once(|| {
        let started = std::thread::Builder::new()
            .name("arclab-gpu stalls".into())
            .spawn(watch);
        if let Err(e) = started {
            tracing::warn!(error = %e, "no thread to watch for queues that stop");
        }
    });
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A new queue of the title's (`id`, its address), whose progress fence is `progress`.
pub(crate) fn queue_made(name: &'static str, id: usize, progress: &ID3D12Fence) {
    state().queues.push(Queue {
        name,
        id,
        progress: progress.clone(),
        last_mark: 0,
        completed: 0,
        since: Instant::now(),
        told: 0,
    });
}

/// The queue `id` set its mark `mark` after a submission.
pub(crate) fn marked(id: usize, mark: u64) {
    if let Some(q) = state().queues.iter_mut().find(|q| q.id == id) {
        q.last_mark = q.last_mark.max(mark);
    }
}

/// The queue `id` (or the processor, with none) waits for `fence` to reach `value`, after its
/// mark `after_mark`. `title_fence` is the title's fence it is, if it is one (held until the
/// wait is met).
pub(crate) fn waits(
    queue: Option<usize>,
    after_mark: u64,
    fence: &ID3D12Fence,
    value: u64,
    title_fence: Option<This>,
    what: &'static str,
) {
    // SAFETY: a plain D3D12 call.
    if unsafe { fence.GetCompletedValue() } >= value {
        return;
    }
    if let Some(f) = title_fence {
        crate::object::add_ref(f);
    }
    state().waits.push(Wait {
        queue,
        after_mark,
        fence: fence.clone(),
        value,
        title_fence,
        what,
        since: Instant::now(),
        told: 0,
    });
}

/// Whether a span that started at `since` and was told `told` times is due to be told again:
/// at [`STILL`], twice that, four times...
fn due(since: Instant, told: u32) -> bool {
    since.elapsed() >= STILL * (1u32 << told.min(16))
}

/// The thread.
fn watch() {
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
        // Waits that are met go (the title's fences they held with them).
        s.waits.retain(|w| {
            // SAFETY: a plain D3D12 call.
            let met = unsafe { w.fence.GetCompletedValue() } >= w.value;
            if met && let Some(f) = w.title_fence {
                crate::object::release_boxed::<crate::fence::Fence>(f);
            }
            !met
        });
        let State { queues, waits } = &mut *s;
        let mut told_any = false;
        for q in queues.iter_mut() {
            // SAFETY: as above.
            let completed = unsafe { q.progress.GetCompletedValue() };
            if completed != q.completed {
                q.completed = completed;
                q.since = Instant::now();
                q.told = 0;
                continue;
            }
            if completed >= q.last_mark || !due(q.since, q.told) {
                continue;
            }
            q.told += 1;
            told_any = true;
            tracing::warn!(
                queue = q.name,
                at_mark = completed,
                last_mark = q.last_mark,
                seconds = format_args!("{:.0}", q.since.elapsed().as_secs_f64()),
                "a B580 queue with work left has not moved"
            );
            for w in waits.iter().filter(|w| w.queue == Some(q.id)) {
                log_wait(w, Some(q.name));
            }
        }
        // Waits put on a queue this thread does not know by that address (a queue reached
        // through another interface of it, say): with every report, so none goes unseen.
        if told_any {
            for w in waits.iter() {
                if let Some(id) = w.queue
                    && !queues.iter().any(|q| q.id == id)
                {
                    tracing::warn!(
                        queue = format_args!("{id:#x}"),
                        "a wait of a queue not known by that address"
                    );
                    log_wait(w, Some("(not known)"));
                }
            }
        }
        for w in waits.iter_mut().filter(|w| w.queue.is_none()) {
            if due(w.since, w.told) {
                w.told += 1;
                log_wait(w, None);
            }
        }
    }
}

fn log_wait(w: &Wait, queue: Option<&'static str>) {
    // SAFETY: a plain D3D12 call.
    let reached = unsafe { w.fence.GetCompletedValue() };
    let in_memory = w.title_fence.map(crate::fence::memory_value);
    tracing::warn!(
        waiter = queue.unwrap_or("the processor"),
        after_mark = w.after_mark,
        what = w.what,
        value = w.value,
        fence_reached = reached,
        ?in_memory,
        seconds = format_args!("{:.0}", w.since.elapsed().as_secs_f64()),
        "a wait not met"
    );
}
