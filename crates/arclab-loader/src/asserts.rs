//! The title's own asserts that stop it on ArcLab where the console goes on, made to go on:
//! each one's `int3` becomes a `nop`, so the title takes the path its code has after it.
//! These are stopgaps, each with what was measured about it; the cause behind each is still to
//! be found and fixed, and then its entry goes.
//!
//! `ARCLAB_ASSERTS=stop` leaves every one as the title has it.

use crate::output::{Done, Site, write};

/// title+0x4dcbc40 appends to a per-frame stream of the title's (base +8, capacity +0x10,
/// position +0x18); when the bytes do not fit it hits `int3` at +0x4dcbc9d, then writes nothing
/// and answers false. On ArcLab a 96 KiB stream fills about 18 s in (80 bytes left, 1,728 to
/// write, about 218 bytes a frame more than are taken out): its two buffers are flushed by
/// title+0x43a6b40 from title+0x6d8da0, which two callers run only when a frame counter of
/// theirs moves on (`lock cmpxchg`), and that counter is not found yet. With the `nop` the
/// append is dropped and the title goes on.
pub const STREAM_FULL: Site = Site {
    at: 0x4dcbc9d,
    what: "a per-frame stream full (the append is dropped)",
    bytes: &[0xcc, 0xeb, 0xea],
};

/// The asserts made to go on.
pub const ALL: [&Site; 1] = [&STREAM_FULL];

/// Makes [`ALL`] go on, unless `ARCLAB_ASSERTS=stop`.
///
/// # Safety
/// The image of `size` bytes at `base` is mapped and no thread runs its code yet.
pub unsafe fn apply(base: usize, size: usize) {
    if std::env::var("ARCLAB_ASSERTS").is_ok_and(|v| v == "stop") {
        tracing::info!("the title's asserts as it has them (ARCLAB_ASSERTS=stop)");
        return;
    }
    for site in ALL {
        let mut code = site.bytes.to_vec();
        code[0] = 0x90;
        // SAFETY: the caller's promise.
        let done = unsafe { write(base, size, site, &code[..1]) };
        let at = format!("title+{:#x}", site.at);
        match done {
            Done::Written => tracing::warn!(at, what = site.what, "a title assert made to go on (a stopgap)"),
            Done::Differs => tracing::warn!(
                at,
                what = site.what,
                "a title assert left alone: its bytes are not the ones expected"
            ),
            Done::Failed(why) => tracing::warn!(at, what = site.what, why, "a title assert not changed"),
        }
    }
}
