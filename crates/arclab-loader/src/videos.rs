//! The title's Bink videos (`Bink2Scarlett.dll`, one of its own libraries): each one it opens
//! goes to the log, and with `ARCLAB_SKIP_INTRO=1` each one is played to its end at once, to
//! get past the start-up videos to the screens behind them. (Every video while it is on, not
//! only the first ones: a lever for getting through the start, not for playing.)
//!
//! The way to fast-forward comes from the victory-amd fork of the VIctory projects
//! (`VICTORY_SKIP_INTRO`), written anew here: after `BinkNextFrame`, the video's frame number
//! (the handle's word at +0x0c) becomes its frame count (+0x08), so the title finds the video
//! at its end; `BinkWait` answers that the next frame need not be waited for. Their notes give
//! the handle's layout (width +0x00, height +0x04, frames +0x08, frame number +0x0c); the log
//! shows what each opened video's handle holds, as a check of it.

use std::ffi::{c_char, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use arclab_image::Image;

use crate::map::Mapped;

const LIBRARY: &str = "bink2scarlett.dll";
const WIDTH: usize = 0x00;
const HEIGHT: usize = 0x04;
const FRAMES: usize = 0x08;
const FRAME_NUMBER: usize = 0x0c;

/// The library's own functions the hooks call on to.
static OPEN: AtomicUsize = AtomicUsize::new(0);
static WAIT: AtomicUsize = AtomicUsize::new(0);
static NEXT_FRAME: AtomicUsize = AtomicUsize::new(0);
static SKIPS: AtomicU64 = AtomicU64::new(0);

/// Whether videos are played to their end at once (`ARCLAB_SKIP_INTRO=1`).
fn skipping() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("ARCLAB_SKIP_INTRO").is_ok_and(|v| v == "1"))
}

/// A handle's word at `offset`.
///
/// # Safety
/// `bink` is a live handle the library gave the title.
unsafe fn word(bink: *const u8, offset: usize) -> u32 {
    // SAFETY: the caller's promise; the handle's first words are plain `u32`s.
    unsafe { bink.add(offset).cast::<u32>().read_unaligned() }
}

/// What the title passes as the video's name: text, or a note that it is not text (a video
/// opened from memory passes its bytes there).
///
/// # Safety
/// `name` is null or points to at least a NUL-terminated name or 128 readable bytes.
unsafe fn name_of(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    let mut bytes = Vec::new();
    for i in 0..128 {
        // SAFETY: the caller's promise.
        let b = unsafe { *name.add(i) } as u8;
        if b == 0 {
            break;
        }
        if !(b.is_ascii_graphic() || b == b' ') {
            return "(not text)".into();
        }
        bytes.push(b);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `BinkOpenWithOptions(name, options, flags)`: the library's own, then the log.
extern "system" fn open_with_options(name: *const c_char, options: *mut c_void, flags: u32) -> *mut u8 {
    // SAFETY: the library's own function, read from the title's import slot.
    let real: extern "system" fn(*const c_char, *mut c_void, u32) -> *mut u8 =
        unsafe { std::mem::transmute(OPEN.load(Ordering::Acquire)) };
    let bink = real(name, options, flags);
    // SAFETY: the title's name argument.
    let name = unsafe { name_of(name) };
    if bink.is_null() {
        tracing::info!(
            name,
            flags = format_args!("{flags:#x}"),
            "a Bink video the title could not open"
        );
    } else {
        // SAFETY: a live handle, just opened.
        let (width, height, frames) = unsafe { (word(bink, WIDTH), word(bink, HEIGHT), word(bink, FRAMES)) };
        tracing::info!(
            name,
            width,
            height,
            frames,
            flags = format_args!("{flags:#x}"),
            played_to_its_end = skipping(),
            "a Bink video the title opened"
        );
    }
    bink
}

/// `BinkWait(video)`: 0, no need to wait, while videos are skipped.
extern "system" fn wait(bink: *mut u8) -> i32 {
    if skipping() {
        return 0;
    }
    // SAFETY: the library's own function, read from the title's import slot.
    let real: extern "system" fn(*mut u8) -> i32 =
        unsafe { std::mem::transmute(WAIT.load(Ordering::Acquire)) };
    real(bink)
}

/// `BinkNextFrame(video)`: the library's own, then the video at its end while videos are
/// skipped.
extern "system" fn next_frame(bink: *mut u8) {
    // SAFETY: the library's own function, read from the title's import slot.
    let real: extern "system" fn(*mut u8) =
        unsafe { std::mem::transmute(NEXT_FRAME.load(Ordering::Acquire)) };
    real(bink);
    if !skipping() || bink.is_null() {
        return;
    }
    // SAFETY: a live handle the title passes; its frame number is a plain `u32`.
    unsafe {
        let frames = word(bink, FRAMES);
        let at = word(bink, FRAME_NUMBER);
        if (2..=100_000).contains(&frames) && at < frames {
            bink.add(FRAME_NUMBER).cast::<u32>().write_unaligned(frames);
            let n = SKIPS.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 16 || n.is_power_of_two() {
                tracing::info!(
                    n,
                    frames,
                    from = at,
                    "a Bink video played to its end (ARCLAB_SKIP_INTRO)"
                );
            }
        }
    }
}

/// Puts the hooks in the title's import slots for the Bink library (bound already): the
/// opening always, waiting and the next frame when videos are skipped.
pub fn apply(image: &Image, mapped: &Mapped) {
    let Ok(modules) = image.imports() else {
        return;
    };
    let mut hooked = 0;
    for module in modules.iter().filter(|m| m.name.eq_ignore_ascii_case(LIBRARY)) {
        for (j, function) in module.functions.iter().enumerate() {
            let slot = module.address_table_rva + 8 * j as u32;
            let (real, hook): (&AtomicUsize, usize) = match function.label().as_str() {
                "BinkOpenWithOptions" => (&OPEN, open_with_options as *const () as usize),
                "BinkWait" if skipping() => (&WAIT, wait as *const () as usize),
                "BinkNextFrame" if skipping() => (&NEXT_FRAME, next_frame as *const () as usize),
                _ => continue,
            };
            let Some(address) = mapped.read_u64(slot).filter(|&a| a != 0) else {
                continue;
            };
            real.store(address as usize, Ordering::Release);
            if mapped.write(slot, hook as u64) {
                hooked += 1;
            }
        }
    }
    tracing::info!(
        hooked,
        played_to_their_end = skipping(),
        "the title's Bink videos watched"
    );
}
