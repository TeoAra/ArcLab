//! Frame pacing: the title sets a frame interval and waits for frame events.
//!
//! On the console the display drives events (the frame's origin, the vertical blank, the
//! flip) once per interval, and the title waits for them: it starts each frame on an origin
//! event, which also hands it the frame's token. ArcLab keeps a clock that ticks once per
//! interval the title set, absolute (start plus whole intervals, so lateness does not add up),
//! and each kind of event happens once per tick.
//!
//! A frame that takes longer than an interval finds its next event already past: the wait
//! ends at once instead of sleeping to the tick after (the VIctory projects measured that
//! sleep at about 17 ms a frame). On a B580 the title's frames will take longer than its 33 ms
//! interval for a while yet, so the clock must never add waiting of its own.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Wait flag: make the frame's token even if the wait times out (the title starts the frame
/// early).
const TOKEN_ON_TIMEOUT: u32 = 2;
/// The interval when the title asks for none.
const SIXTIETH: Duration = Duration::from_micros(16_667);

struct Clock {
    start: Instant,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
/// Frames begun: origin waits that ended.
static FRAMES: AtomicU64 = AtomicU64::new(0);
/// For each event kind (origin, vertical blank, flip; later kinds share the last): the last
/// tick a wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

/// The console's device method `SetFrameIntervalX(output, microseconds, period, flags)`: a
/// frame every `length` microseconds. The period is how many intervals a frame may take to
/// reach the display, not part of the rate.
pub(crate) extern "system" fn set_interval(
    _device: This,
    _output: This,
    length: u32,
    period: u32,
    flags: u32,
) -> HRESULT {
    let interval = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    tracing::info!(?interval, period, flags, "frame interval");
    // A new interval starts now, after the last tick handed out.
    let first = LAST.iter().map(|t| t.load(Ordering::Relaxed)).max().unwrap_or(0);
    *clock() = Some(Clock {
        start: Instant::now(),
        interval,
        first,
    });
    S_OK
}

/// The console's device method `ScheduleFrameEventX(kind, offset, list, flags)`: every kind
/// of event happens at each tick.
pub(crate) extern "system" fn schedule(
    _device: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// The next tick for an event of `kind`: the earliest after the last one a wait for it ended
/// on, and how long until it (zero when it has passed).
fn next_tick(kind: u32) -> (u64, Duration) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval: SIXTIETH,
        first: 0,
    });
    let elapsed = c.start.elapsed().as_nanos();
    let interval = c.interval.as_nanos().max(1);
    // The tick that has passed most recently, and the one after the last wait's.
    let passed = c.first + (elapsed / interval) as u64;
    let tick = (last(kind).load(Ordering::Relaxed) + 1).max(c.first + 1);
    if tick <= passed {
        return (tick.max(passed), Duration::ZERO);
    }
    let at = u128::from(tick - c.first) * interval;
    (tick, Duration::from_nanos(at.saturating_sub(elapsed) as u64))
}

/// The console's device method `WaitFrameEventX(kind, timeout ms, list, flags, token)`: until
/// the event's next tick, or the time-out (then `S_FALSE`). An origin wait hands out the new
/// frame's token: frames are counted, one after another.
pub(crate) extern "system" fn wait(
    _device: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    let (tick, until) = next_tick(kind);
    let limit = Duration::from_millis(u64::from(timeout_ms));
    let hr = if until > limit {
        std::thread::sleep(limit);
        S_FALSE
    } else {
        if !until.is_zero() {
            std::thread::sleep(until);
        }
        last(kind).fetch_max(tick, Ordering::Relaxed);
        S_OK
    };
    if kind == ORIGIN && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        let frame = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
        // SAFETY: the title's token (null is tolerated).
        if let Some(token) = unsafe { token.as_mut() } {
            *token = frame;
        }
    }
    hr
}

/// The console's device method 0x288, `GetFrameStatisticsX(token, kinds, count, statistics)`:
/// no statistics are kept, so none are given (count 0; the VIctory projects' notes give the
/// arguments). The title calls it every frame and reads as many entries as the count says.
pub(crate) extern "system" fn statistics(
    _device: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    // SAFETY: the title's count (null is tolerated).
    if let Some(count) = unsafe { count.as_mut() } {
        *count = 0;
    }
    S_OK
}

/// Frames begun so far.
pub fn frames() -> u64 {
    FRAMES.load(Ordering::Relaxed)
}
