//! The title's Bink videos (`Bink2Scarlett.dll`, one of its own libraries): each one it opens
//! goes to the log, how they decode and play every two seconds (frames shown, decoded and how
//! long, skipped), and the decoding threads and sound system the title sets up;
//! and with `ARCLAB_SKIP_INTRO=1` each one is played to its end at once, to
//! get past the start-up videos to the screens behind them. (Every video while it is on, not
//! only the first ones: a lever for getting through the start, not for playing.)
//!
//! The way to fast-forward comes from the victory-amd fork of the VIctory projects
//! (`VICTORY_SKIP_INTRO`), written anew here: after `BinkNextFrame`, the video's frame number
//! (the handle's word at +0x0c) becomes its frame count (+0x08), so the title finds the video
//! at its end; `BinkWait` answers that the next frame need not be waited for. Their notes give
//! the handle's layout (width +0x00, height +0x04, frames +0x08, frame number +0x0c); the log
//! shows what each opened video's handle holds, as a check of it.

use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use arclab_image::Image;

use crate::map::Mapped;

const LIBRARY: &str = "bink2scarlett.dll";
const WIDTH: usize = 0x00;
const HEIGHT: usize = 0x04;
const FRAMES: usize = 0x08;
const FRAME_NUMBER: usize = 0x0c;
/// The video's frame rate as a fraction (Bink's handle: 30 at 0x14 for the title's videos, measured,
/// after the last frame number at 0x10, -1 before the first; the divisor after it; the open log
/// shows them, as a check).
const FRAME_RATE: usize = 0x14;
const FRAME_RATE_DIV: usize = 0x18;

/// The library's own functions the hooks call on to.
static OPEN: AtomicUsize = AtomicUsize::new(0);
static WAIT: AtomicUsize = AtomicUsize::new(0);
static NEXT_FRAME: AtomicUsize = AtomicUsize::new(0);
static DO_FRAME: AtomicUsize = AtomicUsize::new(0);
static ASYNC_MULTI: AtomicUsize = AtomicUsize::new(0);
static ASYNC_WAIT: AtomicUsize = AtomicUsize::new(0);
static SHOULD_SKIP: AtomicUsize = AtomicUsize::new(0);
static START_THREAD: AtomicUsize = AtomicUsize::new(0);
static SOUND_SYSTEM: AtomicUsize = AtomicUsize::new(0);
static SKIPS: AtomicU64 = AtomicU64::new(0);

/// A hooked function of the library's, called with the arguments the hook got: four integer
/// arguments cover each of the hooked ones (none takes more, or floating point).
type Forward = extern "system" fn(u64, u64, u64, u64) -> u64;

fn library_function(slot: &AtomicUsize) -> Forward {
    // SAFETY: the library's own function, read from the title's import slot before the hook
    // was put there.
    unsafe { std::mem::transmute::<usize, Forward>(slot.load(Ordering::Acquire)) }
}

/// How the title's videos play, over about two seconds at a time, for the log.
#[derive(Default)]
struct Playback {
    since: Option<Instant>,
    /// Frames moved on to (`BinkNextFrame`).
    shown: u32,
    /// Frames decoded (an asynchronous decode found done, or `BinkDoFrame`), and how long.
    decoded: u32,
    decode_micros: u64,
    longest_micros: u64,
    /// Asynchronous decodes the title found not done yet.
    not_ready: u32,
    /// Frames the library said to skip (`BinkShouldSkip`).
    skipped: u32,
    /// `BinkWait` calls, and those that said it was not yet time for the next frame.
    waits: u32,
    early: u32,
    /// When each video's asynchronous decode started.
    started: HashMap<usize, Instant>,
    /// The last video moved on: frame number, frames, frame rate.
    last: (u32, u32, f64),
}

/// Updates the playback counts, and writes them to the log every two seconds.
fn playback(update: impl FnOnce(&mut Playback)) {
    static PLAYBACK: LazyLock<Mutex<Playback>> = LazyLock::new(Mutex::default);
    let mut p = PLAYBACK.lock().unwrap_or_else(|e| e.into_inner());
    update(&mut p);
    let since = *p.since.get_or_insert_with(Instant::now);
    if since.elapsed() < Duration::from_secs(2) {
        return;
    }
    if p.shown + p.decoded + p.not_ready > 0 {
        tracing::info!(
            shown = p.shown,
            decoded = p.decoded,
            decode_ms = format_args!(
                "{:.1}",
                p.decode_micros as f64 / 1000.0 / f64::from(p.decoded.max(1))
            ),
            longest_decode_ms = format_args!("{:.1}", p.longest_micros as f64 / 1000.0),
            not_ready = p.not_ready,
            skipped = p.skipped,
            waits = p.waits,
            early = p.early,
            frame = p.last.0,
            of = p.last.1,
            video_fps = format_args!("{:.2}", p.last.2),
            seconds = format_args!("{:.1}", since.elapsed().as_secs_f64()),
            "the title's Bink videos played"
        );
    }
    let started = std::mem::take(&mut p.started);
    let last = p.last;
    *p = Playback {
        since: Some(Instant::now()),
        started,
        last,
        ..Playback::default()
    };
}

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
        let (width, height, frames, rate, rate_div) = unsafe {
            (
                word(bink, WIDTH),
                word(bink, HEIGHT),
                word(bink, FRAMES),
                word(bink, FRAME_RATE),
                word(bink, FRAME_RATE_DIV),
            )
        };
        tracing::info!(
            name,
            width,
            height,
            frames,
            rate,
            rate_div,
            flags = format_args!("{flags:#x}"),
            played_to_its_end = skipping(),
            "a Bink video the title opened"
        );
    }
    bink
}

/// `BinkWait(video)`: whether it is not yet time for the next frame; 0, no need to wait, while
/// videos are skipped.
extern "system" fn wait(bink: u64, b: u64, c: u64, d: u64) -> u64 {
    if skipping() {
        return 0;
    }
    let early = library_function(&WAIT)(bink, b, c, d);
    playback(|p| {
        p.waits += 1;
        p.early += u32::from(early as u32 != 0);
    });
    early
}

/// `BinkDoFrame(video)`: a frame decoded on the calling thread, timed.
extern "system" fn do_frame(bink: u64, b: u64, c: u64, d: u64) -> u64 {
    let started = Instant::now();
    let done = library_function(&DO_FRAME)(bink, b, c, d);
    let micros = started.elapsed().as_micros() as u64;
    playback(|p| {
        p.decoded += 1;
        p.decode_micros += micros;
        p.longest_micros = p.longest_micros.max(micros);
    });
    done
}

/// `BinkDoFrameAsyncMulti(video, thread indices, thread count)`: a frame's decode started on
/// the library's own threads.
extern "system" fn async_multi(bink: u64, threads: u64, count: u64, d: u64) -> u64 {
    playback(|p| {
        p.started.insert(bink as usize, Instant::now());
    });
    library_function(&ASYNC_MULTI)(bink, threads, count, d)
}

/// `BinkDoFrameAsyncWait(video, microseconds)`: whether the frame's decode is done.
extern "system" fn async_wait(bink: u64, micros: u64, c: u64, d: u64) -> u64 {
    let done = library_function(&ASYNC_WAIT)(bink, micros, c, d);
    playback(|p| {
        if done as u32 == 0 {
            p.not_ready += 1;
        } else if let Some(started) = p.started.remove(&(bink as usize)) {
            let micros = started.elapsed().as_micros() as u64;
            p.decoded += 1;
            p.decode_micros += micros;
            p.longest_micros = p.longest_micros.max(micros);
        }
    });
    done
}

/// `BinkShouldSkip(video)`: whether the title is behind and should skip this frame.
extern "system" fn should_skip(bink: u64, b: u64, c: u64, d: u64) -> u64 {
    let skip = library_function(&SHOULD_SKIP)(bink, b, c, d);
    playback(|p| p.skipped += u32::from(skip as u32 != 0));
    skip
}

/// `BinkStartAsyncThread(thread number, parameter)`: one of the library's decoding threads.
extern "system" fn start_thread(number: u64, parameter: u64, c: u64, d: u64) -> u64 {
    let started = library_function(&START_THREAD)(number, parameter, c, d);
    tracing::info!(
        number = number as u32,
        parameter = format_args!("{parameter:#x}"),
        started = started as u32,
        "a Bink decoding thread started"
    );
    started
}

/// `BinkSetSoundSystem(open, parameter)`: how the videos' sound is to be played.
extern "system" fn sound_system(open: u64, parameter: u64, c: u64, d: u64) -> u64 {
    let set = library_function(&SOUND_SYSTEM)(open, parameter, c, d);
    tracing::info!(
        open = format_args!("{open:#x}"),
        parameter = format_args!("{parameter:#x}"),
        set = set as u32,
        "the Bink videos' sound system"
    );
    set
}

/// `BinkNextFrame(video)`: the library's own, then the video at its end while videos are
/// skipped.
extern "system" fn next_frame(bink: *mut u8) {
    // SAFETY: the library's own function, read from the title's import slot.
    let real: extern "system" fn(*mut u8) =
        unsafe { std::mem::transmute(NEXT_FRAME.load(Ordering::Acquire)) };
    real(bink);
    if !bink.is_null() {
        // SAFETY: a live handle the title passes; its first words are plain `u32`s.
        let (at, frames, rate, div) = unsafe {
            (
                word(bink, FRAME_NUMBER),
                word(bink, FRAMES),
                word(bink, FRAME_RATE),
                word(bink, FRAME_RATE_DIV),
            )
        };
        playback(|p| {
            p.shown += 1;
            p.last = (at, frames, f64::from(rate) / f64::from(div.max(1)));
        });
    }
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
/// opening, waiting, decoding, skipping and moving on, timed and counted for the log; the
/// decoding threads and the sound system, logged.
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
                "BinkWait" => (&WAIT, wait as *const () as usize),
                "BinkNextFrame" => (&NEXT_FRAME, next_frame as *const () as usize),
                "BinkDoFrame" => (&DO_FRAME, do_frame as *const () as usize),
                "BinkDoFrameAsyncMulti" => (&ASYNC_MULTI, async_multi as *const () as usize),
                "BinkDoFrameAsyncWait" => (&ASYNC_WAIT, async_wait as *const () as usize),
                "BinkShouldSkip" => (&SHOULD_SKIP, should_skip as *const () as usize),
                "BinkStartAsyncThread" => (&START_THREAD, start_thread as *const () as usize),
                "BinkSetSoundSystem" => (&SOUND_SYSTEM, sound_system as *const () as usize),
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
