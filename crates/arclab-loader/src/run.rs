//! Running the title: load it, run its TLS callbacks and entry point on a thread of their
//! own, and report what it called and how the run ended.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use arclab_image::Image;
use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_POINTERS, SetUnhandledExceptionFilter,
};
use windows_sys::Win32::System::Threading::{
    ExitThread, GetCurrentProcess, GetCurrentThreadId, TerminateProcess,
};

use crate::bind::{self, Action, BindSummary, CallRecord};
use crate::emulate::{self, Title};
use crate::map::{self, Mapped};
use crate::{LoadError, tls};

/// How a run ended.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// The entry point returned this code.
    Returned(u32),
    /// The title ended itself (`exit`, `abort`, `TerminateProcess`).
    Exited { code: u32, how: &'static str },
    /// An exception nothing in the title handled.
    Crashed {
        code: u32,
        address: usize,
        detail: String,
    },
    /// Still running when the time ran out.
    TimedOut,
}

static ENDED: Mutex<Option<(Outcome, Instant)>> = Mutex::new(None);
static ENDED_SIGNAL: Condvar = Condvar::new();
static TITLE_THREAD: AtomicU32 = AtomicU32::new(0);
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static IMAGE_SIZE: AtomicUsize = AtomicUsize::new(0);

/// The title's images ArcLab mapped (its executable and its libraries): start and end of each.
/// Windows does not know them: what needs to find the image an address lies in asks here (the
/// console instruction handler, the C++ throw).
static TITLE_IMAGES: [(AtomicUsize, AtomicUsize); 16] =
    [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; 16];

/// Records one of the title's images.
pub(crate) fn add_title_image(base: usize, size: usize) {
    for (start, end) in &TITLE_IMAGES {
        if start
            .compare_exchange(0, base, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            end.store(base + size, Ordering::Release);
            return;
        }
    }
    tracing::warn!(
        base = format_args!("{base:#x}"),
        "more title images than ArcLab keeps track of"
    );
}

/// The title's image `at` lies in: its start and end.
pub(crate) fn title_image_of(at: usize) -> Option<(usize, usize)> {
    TITLE_IMAGES.iter().find_map(|(start, end)| {
        let (start, end) = (start.load(Ordering::Acquire), end.load(Ordering::Acquire));
        (start != 0 && at >= start && at < end).then_some((start, end))
    })
}

/// The base of the title's image `at` lies in.
pub(crate) fn title_image_containing(at: usize) -> Option<usize> {
    title_image_of(at).map(|(start, _)| start)
}
/// Exceptions written to the live trace so far (at most 32).
static SEEN: AtomicUsize = AtomicUsize::new(0);
static FIRST_CHANCE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Records how the run ended (the first report wins) and wakes the waiting thread.
pub(crate) fn title_ended(outcome: Outcome) {
    if let Ok(mut ended) = ENDED.lock() {
        if ended.is_none() {
            *ended = Some((outcome, Instant::now()));
        }
        ENDED_SIGNAL.notify_all();
    }
}

/// What to run with.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// How long the title may run.
    pub seconds: u64,
    /// The title's working directory (relative paths it writes through the C runtime land
    /// here, not in its own folder).
    pub workdir: PathBuf,
    /// The live trace: first calls, notes and exceptions as they happen.
    pub live: Option<PathBuf>,
}

/// A finished run.
#[derive(Debug)]
pub struct Report {
    pub outcome: Outcome,
    /// The report as text.
    pub text: String,
}

/// Loads and runs the title at `path`; returns once it ends or the time runs out. The title
/// keeps running inside this process: end it with [`terminate`] after reading the report.
pub fn run(path: &Path, options: &RunOptions) -> Result<Report, LoadError> {
    let started = Instant::now();
    if let Some(live) = &options.live {
        let _ = crate::live::open(live);
        arclab_system::set_live_sink(crate::live::line);
        crate::live::line(&format!("ArcLab run of {}", path.display()));
        // SAFETY: the module handle of this executable.
        let own = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) };
        crate::live::line(&format!("arclab.exe at {:#x}", own as usize));
    }
    let bytes: &'static [u8] = Box::leak(
        std::fs::read(path)
            .map_err(|_| LoadError::Layout("cannot read the title's executable"))?
            .into_boxed_slice(),
    );
    let image = Image::parse(bytes)?;
    let mapped = map::map(&image)?;
    IMAGE_BASE.store(mapped.base(), Ordering::Relaxed);
    IMAGE_SIZE.store(mapped.size(), Ordering::Relaxed);
    crate::run::add_title_image(mapped.base(), mapped.size());

    let mut exports = HashMap::new();
    if let Some(e) = image.exports()? {
        for entry in e.entries.iter().filter(|e| e.rva != 0) {
            if let Some(name) = &entry.name {
                exports.insert(name.clone(), mapped.at(entry.rva));
            }
        }
    }
    // XMemAlloc and XMemFree go through the title's own allocator when it exports one.
    arclab_system::xmem::set_allocation_hooks(exports.get("__XMemAllocationHooks__").copied().unwrap_or(0));
    crate::title_dll::add_executable(
        &path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
        mapped.base(),
        exports.clone(),
    );
    services(path, mapped.base(), options);

    let summary = bind::bind(&image, &mapped)?;
    crate::videos::apply(&image, &mapped);
    let unwind = mapped.register_unwind(&image)?;
    let tls_dir = options
        .workdir
        .parent()
        .map_or_else(|| options.workdir.join("tls"), |p| p.join("tls"));
    let title_tls = tls::prepare(&image, &mapped, &tls_dir)?;
    emulate::set_title(Title {
        base: mapped.base(),
        path: path.to_owned(),
        tls_callbacks: title_tls
            .as_ref()
            .map(|t| t.callbacks.clone())
            .unwrap_or_default(),
    });
    mapped.protect(&image)?;
    // SAFETY: the title's image, mapped; none of its code runs yet.
    unsafe {
        crate::output::apply(mapped.base(), mapped.size());
        crate::asserts::apply(mapped.base(), mapped.size());
        crate::trace::apply(mapped.base(), mapped.size());
    }
    if let Ok(text) = std::env::var("ARCLAB_PEEK") {
        let peeks = PEEKS.get_or_init(|| peeks_from(&text));
        tracing::info!(
            peeks = peeks.len(),
            "title memory written out if the title stops (ARCLAB_PEEK)"
        );
    }

    std::fs::create_dir_all(&options.workdir)
        .map_err(|_| LoadError::Layout("cannot create the working directory"))?;
    std::env::set_current_dir(&options.workdir)
        .map_err(|_| LoadError::Layout("cannot enter the working directory"))?;

    // SAFETY: plain registrations of functions that live as long as the process.
    unsafe {
        AddVectoredExceptionHandler(1, Some(first_chance));
        SetUnhandledExceptionFilter(Some(unhandled));
    }

    let entry = mapped.at(image.header.entry_rva);
    let base = mapped.base();
    let thread_tls = title_tls.clone();
    let title_thread = std::thread::Builder::new()
        .name("title".into())
        .stack_size(16 << 20)
        .spawn(move || {
            // SAFETY: GetCurrentThreadId has no preconditions.
            TITLE_THREAD.store(unsafe { GetCurrentThreadId() }, Ordering::Relaxed);
            // SAFETY: the title's TLS callbacks and entry point run, which is the point of
            // the run (Windows gave this thread its copy of the title's TLS template).
            unsafe {
                // The title's libraries first, dependencies first, as the Windows loader does.
                crate::title_dll::attach_all();
                if let Some(t) = &thread_tls {
                    t.run_callbacks(base, 1);
                }
                let start: unsafe extern "system" fn() -> u32 = std::mem::transmute(entry);
                let code = start();
                title_ended(Outcome::Returned(code));
            }
        })
        .map_err(|_| LoadError::Layout("cannot start the title's thread"))?;
    // The thread may be ended by the title itself; it is never joined.
    drop(title_thread);

    let limit = Duration::from_secs(options.seconds);
    let mut ended = ENDED.lock().unwrap_or_else(|e| e.into_inner());
    while ended.is_none() && started.elapsed() < limit {
        let left = limit.saturating_sub(started.elapsed());
        ended = ENDED_SIGNAL
            .wait_timeout(ended, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    let (outcome, at) = ended.clone().unwrap_or((Outcome::TimedOut, Instant::now()));
    drop(ended);
    if matches!(outcome, Outcome::TimedOut) {
        // The title's own state asked for, and where every thread of the title is when the
        // time ran out: what it waits for.
        crate::live::line("the time ran out; the threads:");
        write_peeks();
        dump_threads();
    }

    let text = report(
        path,
        &image,
        &mapped,
        &summary,
        unwind,
        title_tls.as_ref(),
        &outcome,
        at - started,
    );
    Ok(Report { outcome, text })
}

/// Ends this process at once, with no exit handlers: the title registered its own with the
/// shared C runtime, and they must not run.
pub fn terminate(code: u32) -> ! {
    // SAFETY: ends the current process.
    unsafe {
        TerminateProcess(GetCurrentProcess(), code);
    }
    unreachable!("TerminateProcess returned")
}

/// Informational exception codes the title raises on purpose.
fn informational(code: NTSTATUS) -> bool {
    matches!(
        code as u32,
        0xe06d_7363 // a C++ throw
            | 0x406d_1388 // naming a thread for a debugger
            | 0x4001_0006 // OutputDebugString
            | 0x4001_000a // OutputDebugString (wide)
    )
}

/// Writes down the first exceptions raised (before anything handles them).
unsafe extern "system" fn first_chance(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: Windows passes valid exception pointers.
    let record = unsafe { &*(*info).ExceptionRecord };
    // Trace points (`trace.rs`): written down, and the thread goes on as if nothing happened.
    let code = record.ExceptionCode as u32;
    if matches!(code, 0x8000_0003 | 0x8000_0004)
        // SAFETY: the faulting thread's context, from the exception.
        && let Some(context) = unsafe { (*info).ContextRecord.as_mut() }
        // SAFETY: as above.
        && unsafe { crate::trace::handle(code, record.ExceptionAddress as usize, context) }
    {
        return -1; // EXCEPTION_CONTINUE_EXECUTION
    }
    // The console processor's own instructions: done, and the title's code rewritten so that
    // they do not raise this again (`console_cpu`).
    if record.ExceptionCode as u32 == 0xc000_001d
        // SAFETY: the faulting thread's context, from the exception.
        && let Some(context) = unsafe { (*info).ContextRecord.as_mut() }
        // SAFETY: as above.
        && unsafe { crate::console_cpu::handle(context) }
    {
        return -1; // EXCEPTION_CONTINUE_EXECUTION
    }
    if informational(record.ExceptionCode) || SEEN.fetch_add(1, Ordering::Relaxed) >= 32 {
        return 0; // EXCEPTION_CONTINUE_SEARCH
    }
    // Written first and without the heap, which may be what broke: the bare facts, then
    // each look-up on a line of its own, so that one failing leaves the others.
    let mut out = Fixed::new();
    let _ = write!(
        out,
        "exception {:#010x} at {:#x} on thread {}",
        record.ExceptionCode as u32,
        record.ExceptionAddress as usize,
        // SAFETY: no preconditions.
        unsafe { GetCurrentThreadId() }
    );
    crate::live::raw(out.bytes());
    let mut out = Fixed::new();
    let _ = out.write_str("  at ");
    write_place(&mut out, record.ExceptionAddress as usize);
    if record.ExceptionCode == EXCEPTION_ACCESS_VIOLATION {
        let _ = write!(
            out,
            " ({} {:#x})",
            ["reading", "writing"]
                .get(record.ExceptionInformation[0])
                .unwrap_or(&"executing"),
            record.ExceptionInformation[1]
        );
    }
    crate::live::raw(out.bytes());
    // The registers, and the title's code addresses on its stack: the stack walk stops at
    // the title's frames, and these show which object it read and who called.
    // SAFETY: Windows passes valid exception pointers, with the thread's context.
    if let Some(c) = unsafe { (*info).ContextRecord.as_ref() } {
        let mut out = Fixed::new();
        let _ = write!(
            out,
            "  registers: rax={:#x} rbx={:#x} rcx={:#x} rdx={:#x} rsi={:#x} rdi={:#x} rbp={:#x} rsp={:#x} r8={:#x} r9={:#x} r10={:#x} r11={:#x} r12={:#x} r13={:#x} r14={:#x} r15={:#x}",
            c.Rax,
            c.Rbx,
            c.Rcx,
            c.Rdx,
            c.Rsi,
            c.Rdi,
            c.Rbp,
            c.Rsp,
            c.R8,
            c.R9,
            c.R10,
            c.R11,
            c.R12,
            c.R13,
            c.R14,
            c.R15
        );
        crate::live::raw(out.bytes());
        let mut out = Fixed::new();
        let _ = out.write_str("  unwound from there: ");
        write_unwound(&mut out, c);
        crate::live::raw(out.bytes());
    }
    // The stack on a line of its own: if walking it fails, the line above is written.
    let mut out = Fixed::new();
    let _ = out.write_str("  stack: ");
    write_stack(&mut out);
    crate::live::raw(out.bytes());
    // The heap may be broken: the report's list is written only when it is not.
    if !matches!(record.ExceptionCode as u32, 0xc000_0374 | 0xc000_00fd)
        && let Ok(mut list) = FIRST_CHANCE.try_lock()
    {
        list.push(describe(
            record.ExceptionCode,
            record.ExceptionAddress as usize,
            &record.ExceptionInformation,
        ));
    }
    0 // EXCEPTION_CONTINUE_SEARCH
}

/// An exception nothing handled: record it and end the thread it happened on.
unsafe extern "system" fn unhandled(info: *const EXCEPTION_POINTERS) -> i32 {
    // SAFETY: Windows passes valid exception pointers.
    let record = unsafe { &*(*info).ExceptionRecord };
    let address = record.ExceptionAddress as usize;
    // Where it came from, unwound from its context (first-chance lines leave out C++ throws,
    // which the title makes and catches all the time), and for a C++ exception its type and
    // message.
    let mut out = Fixed::new();
    let _ = write!(out, "unhandled exception {:#010x}", record.ExceptionCode as u32);
    if record.ExceptionCode as u32 == 0xe06d_7363 && record.NumberParameters >= 4 {
        write_cpp_exception(&mut out, &record.ExceptionInformation);
    }
    crate::live::raw(out.bytes());
    // SAFETY: the faulting thread's context, from the exception.
    if let Some(c) = unsafe { (*info).ContextRecord.as_ref() } {
        let mut out = Fixed::new();
        let _ = out.write_str("  unwound from there: ");
        write_unwound(&mut out, c);
        crate::live::raw(out.bytes());
    }
    // The title's own state asked for (`ARCLAB_PEEK`), then where every other thread is
    // (once): what the title waits for.
    write_peeks();
    dump_threads();
    title_ended(Outcome::Crashed {
        code: record.ExceptionCode as u32,
        address,
        detail: describe(record.ExceptionCode, address, &record.ExceptionInformation),
    });
    // SAFETY: ends the thread that faulted; the waiting thread writes the report.
    unsafe { ExitThread(record.ExceptionCode as u32) }
}

/// Whether `len` bytes at `at` are committed and readable (looked up, not touched).
fn readable(at: usize, len: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
    };
    if at == 0 {
        return false;
    }
    let mut m = MEMORY_BASIC_INFORMATION {
        BaseAddress: std::ptr::null_mut(),
        AllocationBase: std::ptr::null_mut(),
        AllocationProtect: 0,
        PartitionId: 0,
        RegionSize: 0,
        State: 0,
        Protect: 0,
        Type: 0,
    };
    // SAFETY: a query into our structure.
    let got = unsafe { VirtualQuery(at as *const _, &mut m, size_of::<MEMORY_BASIC_INFORMATION>()) };
    got != 0
        && m.State == MEM_COMMIT
        && m.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0
        && at + len <= m.BaseAddress as usize + m.RegionSize
}

/// Title memory written to the log when the title stops (`ARCLAB_PEEK`), for looking at the
/// title's own state at an assert: `[*]offset[+add]:bytes[#count]` from the image's base,
/// comma-separated. `*` takes the 8-byte pointer at the offset and shows the bytes it points
/// to, from `add` bytes on (a field of the object it points to); `#count` does so for that
/// many pointers one after another. Read before the title
/// starts, so that the handler allocates nothing.
static PEEKS: std::sync::OnceLock<Vec<Peek>> = std::sync::OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Peek {
    offset: usize,
    bytes: usize,
    through_pointer: bool,
    /// Bytes after where the pointer points.
    add: usize,
    count: usize,
}

/// The peeks `text` asks for; what does not read as one is left out.
fn peeks_from(text: &str) -> Vec<Peek> {
    let number = |s: &str| -> Option<usize> {
        let s = s.trim();
        match s.strip_prefix("0x") {
            Some(hex) => usize::from_str_radix(hex, 16).ok(),
            None => s.parse().ok(),
        }
    };
    text.split(',')
        .filter_map(|item| {
            let item = item.trim();
            let (through_pointer, item) = match item.strip_prefix('*') {
                Some(rest) => (true, rest),
                None => (false, item),
            };
            let (offset, rest) = item.split_once(':')?;
            let (offset, add) = match offset.split_once('+') {
                Some((o, a)) if through_pointer => (o, number(a)?),
                Some(_) => return None,
                None => (offset, 0),
            };
            let (bytes, count) = match rest.split_once('#') {
                Some((b, n)) => (b, number(n)?),
                None => (rest, 1),
            };
            Some(Peek {
                offset: number(offset)?,
                bytes: number(bytes)?.clamp(1, 256),
                through_pointer,
                add,
                count: if through_pointer { count.clamp(1, 64) } else { 1 },
            })
        })
        .collect()
}

/// Writes the [`PEEKS`] asked for, each on a line of its own.
fn write_peeks() {
    let Some(peeks) = PEEKS.get() else {
        return;
    };
    let base = IMAGE_BASE.load(Ordering::Relaxed);
    for p in peeks {
        for i in 0..p.count {
            let mut out = Fixed::new();
            let at = if p.through_pointer {
                let slot = base + p.offset + i * 8;
                let pointer = read_at::<usize>(slot).unwrap_or(0);
                let _ = write!(
                    out,
                    "  peek *title+{:#x}[{i}] = {pointer:#x} +{:#x}:",
                    p.offset, p.add
                );
                pointer + p.add
            } else {
                let _ = write!(out, "  peek title+{:#x}:", p.offset);
                base + p.offset
            };
            if readable(at, p.bytes) {
                for k in 0..p.bytes {
                    let byte = read_at::<u8>(at + k).unwrap_or(0);
                    let _ = write!(out, "{}{byte:02x}", if k % 8 == 0 { " " } else { "" });
                }
            } else {
                let _ = out.write_str(" not readable");
            }
            crate::live::raw(out.bytes());
        }
    }
}

/// Reads a value at `at` if it is readable.
fn read_at<T: Copy>(at: usize) -> Option<T> {
    // SAFETY: checked readable; unaligned reads are fine for these plain values.
    readable(at, size_of::<T>()).then(|| unsafe { (at as *const T).read_unaligned() })
}

/// Writes the NUL-terminated text at `at` (at most 160 bytes), if readable.
fn write_text(out: &mut Fixed, at: usize) {
    for i in 0..160 {
        match read_at::<u8>(at + i) {
            Some(0) | None => return,
            Some(b) => {
                let _ = out.write_char(if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '?'
                });
            }
        }
    }
}

/// A C++ exception's type and, for one of `std::exception`'s, its message: from the
/// exception's information (`[1]` the object, `[2]` its throw information, `[3]` the base the
/// throw information's offsets are from), as MSVC lays them out on x64.
fn write_cpp_exception(out: &mut Fixed, info: &[usize; 15]) {
    let (object, throw) = (info[1], info[2]);
    // Raised by Windows' own throw from one of the title's images, the base is 0 (`cxx`).
    let base = if info[3] != 0 {
        info[3]
    } else {
        crate::cxx::image_base_of(throw)
    };
    // ThrowInfo: attributes, unwind, forward compatibility, catchable types (offsets).
    let Some(types) = read_at::<i32>(throw + 12) else {
        return;
    };
    let types = base.wrapping_add_signed(types as isize);
    let Some(count) = read_at::<i32>(types) else {
        return;
    };
    let mut is_std_exception = false;
    for i in 0..count.clamp(0, 8) as usize {
        let Some(t) = read_at::<i32>(types + 4 + 4 * i) else {
            break;
        };
        // CatchableType: properties, then the type descriptor's offset; its name is at +16.
        let Some(descriptor) = read_at::<i32>(base.wrapping_add_signed(t as isize) + 4) else {
            break;
        };
        let name = base.wrapping_add_signed(descriptor as isize) + 16;
        if i == 0 {
            let _ = out.write_str(", C++ type ");
            write_text(out, name);
        }
        // `.?AVexception@std@@`.
        let mut tag = [0u8; 19];
        for (k, b) in tag.iter_mut().enumerate() {
            *b = read_at::<u8>(name + k).unwrap_or(0);
        }
        is_std_exception |= &tag == b".?AVexception@std@@";
    }
    // `std::exception`: the table, then the message (`__std_exception_data::_What`).
    if is_std_exception && let Some(what) = read_at::<usize>(object + 8) {
        let _ = out.write_str(", what: ");
        write_text(out, what);
    }
}

/// An address as `title+0x…` when it lies in the title's image.
fn place(address: usize) -> String {
    let (base, size) = (
        IMAGE_BASE.load(Ordering::Relaxed),
        IMAGE_SIZE.load(Ordering::Relaxed),
    );
    if (base..base + size).contains(&address) {
        format!("title+{:#x}", address - base)
    } else {
        format!("{address:#x}")
    }
}

fn describe(code: NTSTATUS, address: usize, information: &[usize; 15]) -> String {
    let name = match code as u32 {
        0xc000_0005 => "access violation",
        0xc000_001d => "illegal instruction",
        0xc000_0096 => "privileged instruction",
        0xc000_0094 => "integer division by zero",
        0xc000_00fd => "stack overflow",
        0x8000_0003 => "breakpoint",
        0xc000_0409 => "stack buffer overrun (fast fail)",
        0xc000_0374 => "heap corruption",
        _ => "exception",
    };
    let mut text = format!("{name} {:#010x} at {}", code as u32, place(address));
    if code == EXCEPTION_ACCESS_VIOLATION {
        let kind = match information[0] {
            0 => "reading",
            1 => "writing",
            8 => "executing",
            _ => "touching",
        };
        let _ = write!(text, ", {kind} {:#x}", information[1]);
    }
    text
}

fn call_line(r: &CallRecord) -> String {
    let b = bind::binding(r.index);
    let (module, function, how) = b.as_ref().map_or(("?", "?", "?"), |b| {
        (
            b.module.trim_end_matches(".dll"),
            b.function.as_str(),
            b.action.label(),
        )
    });
    format!(
        "{:>8.3} s  {module} {function}  [{how}]  rcx={:#x} rdx={:#x} r8={:#x} r9={:#x}  from {}",
        r.millis as f64 / 1000.0,
        r.args[0],
        r.args[1],
        r.args[2],
        r.args[3],
        place(r.caller)
    )
}

#[allow(clippy::too_many_arguments)]
fn report(
    path: &Path,
    image: &Image,
    mapped: &Mapped,
    summary: &BindSummary,
    unwind: u32,
    title_tls: Option<&tls::TitleTls>,
    outcome: &Outcome,
    elapsed: Duration,
) -> String {
    let mut out = String::new();
    let w = &mut out;
    let _ = writeln!(w, "ArcLab run of {}", path.display());
    if mapped.relocations == 0 {
        let _ = writeln!(
            w,
            "  mapped     {:#x} (its preferred base), {:.1} MB",
            mapped.base(),
            mapped.size() as f64 / 1e6
        );
    } else {
        let _ = writeln!(
            w,
            "  mapped     {:#x} (relocated from {:#x}: {} addresses changed)",
            mapped.base(),
            mapped.preferred,
            mapped.relocations
        );
    }
    let _ = writeln!(w, "  unwind     {unwind} functions registered");
    match title_tls {
        Some(t) => {
            let _ = writeln!(
                w,
                "  TLS        index {}, {}-byte template, {} callbacks, {} loads of the TLS array redirected",
                t.index,
                t.size,
                t.callbacks.len(),
                t.redirected
            );
        }
        None => {
            let _ = writeln!(w, "  TLS        none");
        }
    }
    let total = summary.direct + summary.forwarded + summary.emulated + summary.provided + summary.missing;
    let _ = writeln!(
        w,
        "  imports    {total}: {} runtime bound directly, {} forwarded, {} emulated, {} console functions served by ArcLab, {} missing",
        summary.direct, summary.forwarded, summary.emulated, summary.provided, summary.missing
    );
    if !summary.not_on_pc.is_empty() {
        let _ = writeln!(w, "             not on this PC: {}", summary.not_on_pc.join(", "));
    }
    let _ = writeln!(w, "  entry      title+{:#x}", image.header.entry_rva);
    let ending = match outcome {
        Outcome::Returned(code) => format!("the entry point returned {code}"),
        Outcome::Exited { code, how } => format!("the title ended itself ({how}, code {code})"),
        Outcome::Crashed { detail, .. } => format!("crashed: {detail}"),
        Outcome::TimedOut => "still running when the time ran out".to_owned(),
    };
    let _ = writeln!(w, "  outcome    {ending}, after {:.1} s", elapsed.as_secs_f64());

    let first = bind::first_calls();
    let _ = writeln!(w, "\nfirst call of each function, in order ({}):", first.len());
    for (i, r) in first.iter().enumerate() {
        let _ = writeln!(w, "{:>5} {}", i + 1, call_line(r));
    }

    let missing: Vec<String> = first
        .iter()
        .filter_map(|r| bind::binding(r.index))
        .filter(|b| matches!(b.action, Action::Missing(_)))
        .map(|b| format!("{} {}", b.module, b.function))
        .collect();
    let _ = writeln!(w, "\nmissing functions it called, in order ({}):", missing.len());
    for m in &missing {
        let _ = writeln!(w, "  {m}");
    }

    let notes = arclab_system::notes();
    if !notes.is_empty() {
        let _ = writeln!(
            w,
            "\nwhat the title asked of ArcLab's console services ({}):",
            notes.len()
        );
        for n in &notes {
            let _ = writeln!(w, "  {n}");
        }
    }

    let asked = emulate::asked();
    let lists: [(&str, &Vec<String>); 1] = [("COM classes it asked for", &asked.com_classes)];
    for (title, list) in lists {
        if !list.is_empty() {
            let _ = writeln!(w, "\n{title} ({}):", list.len());
            for item in list {
                let _ = writeln!(w, "  {item}");
            }
        }
    }
    if !asked.threads.is_empty() {
        let _ = writeln!(w, "\nthreads it asked to start ({}):", asked.threads.len());
        for &start in &asked.threads {
            let _ = writeln!(w, "  at {}", place(start));
        }
    }
    if let Some(filter) = asked.exception_filter {
        let _ = writeln!(
            w,
            "\nits unhandled-exception filter (not installed): {}",
            place(filter)
        );
    }
    let exceptions = FIRST_CHANCE.try_lock().map(|l| l.clone()).unwrap_or_default();
    if !exceptions.is_empty() {
        let _ = writeln!(w, "\nexceptions raised (before any handler), in order:");
        for e in &exceptions {
            let _ = writeln!(w, "  {e}");
        }
    }

    let recent = bind::recent_calls();
    let shown = recent.len().min(20);
    let _ = writeln!(w, "\nlast {shown} calls before the end:");
    for r in &recent[recent.len() - shown..] {
        let _ = writeln!(w, "      {}", call_line(r));
    }

    let mut counts: Vec<_> = bind::bindings().into_iter().filter(|b| b.calls() > 0).collect();
    counts.sort_by_key(|b| std::cmp::Reverse(b.calls()));
    let _ = writeln!(
        w,
        "\ncalls per function (most called first, {} functions called):",
        counts.len()
    );
    for b in counts.iter().take(30) {
        let _ = writeln!(
            w,
            "  {:>10}  {} {}",
            b.calls(),
            b.module.trim_end_matches(".dll"),
            b.function
        );
    }
    out
}

/// Text built in a fixed buffer: exception handlers write with it, because the heap may be
/// the thing that broke (`STATUS_HEAP_CORRUPTION`): no allocation, no lock but the trace's.
struct Fixed {
    buf: [u8; 4096],
    len: usize,
}

impl Fixed {
    fn new() -> Self {
        Fixed {
            buf: [0; 4096],
            len: 0,
        }
    }
    fn bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl std::fmt::Write for Fixed {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let n = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

/// Writes an address as `title+offset`, `module+offset` or plain, without allocating.
fn write_place(out: &mut Fixed, address: usize) {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    let (base, size) = (
        IMAGE_BASE.load(Ordering::Relaxed),
        IMAGE_SIZE.load(Ordering::Relaxed),
    );
    if (base..base + size).contains(&address) {
        let _ = write!(out, "title+{:#x}", address - base);
        return;
    }
    let mut module = std::ptr::null_mut();
    // SAFETY: looks up the module holding an address, without taking a reference.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut module,
        )
    } != 0;
    if !found {
        let _ = write!(out, "{address:#x}");
        return;
    }
    let mut name = [0u16; 260];
    // SAFETY: a module handle and a buffer of 260 units.
    let len = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) } as usize;
    let file = &name[..len];
    let start = file
        .iter()
        .rposition(|&c| c == u16::from(b'\\'))
        .map_or(0, |i| i + 1);
    for &c in &file[start..] {
        let _ = out.write_char(char::from_u32(u32::from(c)).unwrap_or('?'));
    }
    let _ = write!(out, "+{:#x}", address - module as usize);
}

/// Writes the faulting thread's callers, unwound from the exception's context with the
/// function tables (the title's are registered when it is mapped): innermost first, at most
/// 48 (deep enough to reach the title through the card's compiler), without allocating.
fn write_unwound(out: &mut Fixed, context: &windows_sys::Win32::System::Diagnostics::Debug::CONTEXT) {
    use windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits;
    let (mut low, mut high) = (0usize, 0usize);
    // SAFETY: writes the limits of the calling thread's stack, the one that faulted.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    write_unwound_within(out, context, low, high);
}

/// [`write_unwound`] for a thread whose stack lies in `[low, high)`.
fn write_unwound_within(
    out: &mut Fixed,
    context: &windows_sys::Win32::System::Diagnostics::Debug::CONTEXT,
    low: usize,
    high: usize,
) {
    use windows_sys::Win32::System::Diagnostics::Debug::{RtlLookupFunctionEntry, RtlVirtualUnwind};
    let mut c = *context;
    // A call through a null pointer: the caller's return address is at the stack pointer.
    if c.Rip == 0 && (c.Rsp as usize) >= low && (c.Rsp as usize) + 8 <= high {
        let _ = out.write_str("(a call to 0) ");
        // SAFETY: inside the thread's stack, checked above.
        c.Rip = unsafe { (c.Rsp as *const u64).read() };
        c.Rsp += 8;
    }
    for i in 0..48 {
        if c.Rip == 0 || (c.Rsp as usize) < low || (c.Rsp as usize) >= high {
            return;
        }
        if i > 0 {
            let _ = out.write_str(" < ");
        }
        write_place(out, c.Rip as usize);
        let mut image = 0u64;
        // SAFETY: looks up the function table entry of an address; no history table.
        let entry = unsafe { RtlLookupFunctionEntry(c.Rip, &mut image, std::ptr::null_mut()) };
        if entry.is_null() {
            // A leaf function: its return address is at the stack pointer.
            // SAFETY: inside the thread's stack, checked above.
            c.Rip = unsafe { (c.Rsp as *const u64).read() };
            c.Rsp += 8;
            continue;
        }
        // A function that keeps its frame in a register (its unwind data's frame register, byte 3
        // of UNWIND_INFO): unwinding reads the stack from that register, so it must point into
        // the thread's stack. Measured: a thread caught with that register at 0 made the unwind
        // read address 0, and the dump ended ArcLab instead of the run.
        // SAFETY: the entry's unwind data, inside the image the look-up found.
        let unwind = unsafe { (image as usize + (*entry).Anonymous.UnwindInfoAddress as usize) as *const u8 };
        let frame_register = if readable(unwind as usize, 4) {
            // SAFETY: checked readable.
            let byte = unsafe { *unwind.add(3) };
            byte & 0x0f
        } else {
            0
        };
        if frame_register != 0 {
            let registers = [
                c.Rax, c.Rcx, c.Rdx, c.Rbx, c.Rsp, c.Rbp, c.Rsi, c.Rdi, c.R8, c.R9, c.R10, c.R11, c.R12,
                c.R13, c.R14, c.R15,
            ];
            let value = registers[usize::from(frame_register)] as usize;
            if value < low || value >= high {
                let _ = out.write_str(" < (a frame outside the stack)");
                return;
            }
        }
        let mut handler = std::ptr::null_mut();
        let mut frame = 0u64;
        // SAFETY: unwinds one frame of `c` with its function's own unwind data.
        unsafe {
            RtlVirtualUnwind(
                0,
                image,
                c.Rip,
                entry,
                &mut c,
                &mut handler,
                &mut frame,
                std::ptr::null_mut(),
            )
        };
    }
}

/// Writes where every other thread of the process is, once: its id and name, and its callers
/// unwound from its context (each thread is suspended only while its context is read). A
/// thread the title waits for shows what it waits on.
fn dump_threads() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, GetThreadContext};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription, OpenThread, ResumeThread,
        SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
    };
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: plain Win32 calls on this process's threads; each handle is closed.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot.is_null() || snapshot as isize == -1 {
                return;
            }
            let (pid, me) = (GetCurrentProcessId(), GetCurrentThreadId());
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            let mut more = Thread32First(snapshot, &mut entry) != 0;
            let mut shown = 0;
            while more && shown < 160 {
                if entry.th32OwnerProcessID == pid && entry.th32ThreadID != me {
                    let thread = OpenThread(
                        THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                        0,
                        entry.th32ThreadID,
                    );
                    if !thread.is_null() {
                        // (`GetThreadContext` takes a context on 16 bytes; windows-sys's type
                        // is not aligned so)
                        #[repr(C, align(16))]
                        struct Aligned(CONTEXT);
                        let mut aligned: Aligned = std::mem::zeroed();
                        let context = &mut aligned.0;
                        // CONTEXT_AMD64 | CONTROL | INTEGER
                        context.ContextFlags = 0x0010_0003;
                        let got = SuspendThread(thread) != u32::MAX && {
                            let ok = GetThreadContext(thread, context) != 0;
                            ResumeThread(thread);
                            ok
                        };
                        let mut out = Fixed::new();
                        let _ = write!(out, "thread {}", entry.th32ThreadID);
                        let mut name: *mut u16 = std::ptr::null_mut();
                        if GetThreadDescription(thread, &mut name) >= 0 && !name.is_null() {
                            let mut len = 0;
                            while len < 64 && *name.add(len) != 0 {
                                len += 1;
                            }
                            if len > 0 {
                                let _ = out.write_str(" \"");
                                for &c in std::slice::from_raw_parts(name, len) {
                                    let _ = out.write_char(char::from_u32(u32::from(c)).unwrap_or('?'));
                                }
                                let _ = out.write_str("\"");
                            }
                            windows_sys::Win32::Foundation::LocalFree(name.cast());
                        }
                        if got {
                            // Its stack's limits, from its thread block (`NtCurrentTeb`'s
                            // NT_TIB: the stack's base at +8, its limit at +16): the
                            // thread's own read of gs:[0x30] is its block's address.
                            let (low, high) = stack_of(thread).unwrap_or((context.Rsp as usize, usize::MAX));
                            let _ = out.write_str(": ");
                            write_unwound_within(&mut out, context, low, high);
                        }
                        crate::live::raw(out.bytes());
                        CloseHandle(thread);
                        shown += 1;
                    }
                }
                more = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
    });
}

/// The stack of `thread` (of this process): its low and high ends, from its thread block.
///
/// # Safety
/// `thread` is a handle to a thread of this process with query access.
unsafe fn stack_of(thread: windows_sys::Win32::Foundation::HANDLE) -> Option<(usize, usize)> {
    #[repr(C)]
    struct Basic {
        exit_status: i32,
        teb: usize,
        client_id: [usize; 2],
        affinity: usize,
        priority: i32,
        base_priority: i32,
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationThread(
            thread: windows_sys::Win32::Foundation::HANDLE,
            class: u32,
            info: *mut Basic,
            len: u32,
            ret: *mut u32,
        ) -> i32;
    }
    let mut basic = Basic {
        exit_status: 0,
        teb: 0,
        client_id: [0; 2],
        affinity: 0,
        priority: 0,
        base_priority: 0,
    };
    // SAFETY: class 0 (ThreadBasicInformation) into a structure of its size.
    let status = unsafe {
        NtQueryInformationThread(
            thread,
            0,
            &mut basic,
            size_of::<Basic>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status < 0 || basic.teb == 0 {
        return None;
    }
    let high = read_at::<usize>(basic.teb + 8)?;
    let low = read_at::<usize>(basic.teb + 16)?;
    (low < high).then_some((low, high))
}

/// Writes the calling thread's stack, innermost first (at most 40 frames), without
/// allocating.
fn write_stack(out: &mut Fixed) {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    let mut frames = [std::ptr::null_mut(); 40];
    // SAFETY: a buffer of 40 frames.
    let n = unsafe {
        RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut())
    };
    for (i, &frame) in frames[..n as usize].iter().enumerate() {
        if i > 0 {
            let _ = out.write_str(" < ");
        }
        write_place(out, frame as usize);
    }
}

/// Sets up the services before the title runs: where the title is, its manifest's identity,
/// the console's drives (`G:` the title's folder, `T:` temporary files), its storage under
/// ArcLab's folder, the console model (Series S), the loader's hooks, and the services'
/// messages into the live trace.
fn services(path: &Path, base: usize, options: &RunOptions) {
    use arclab_services::{console, modules::files, runtime};
    crate::live::install_tracing();
    runtime::set_main_image(base);
    runtime::set_image_path(base, path);
    let title_dir = path.parent().unwrap_or(Path::new("."));
    let manifest = std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = runtime::Title::from_manifest(&manifest);
    let data = options
        .workdir
        .parent()
        .unwrap_or(&options.workdir)
        .join("titles")
        .join(format!("{:08X}", title.id));
    let storage = data.join("storage");
    let temp = data.join("temp");
    let _ = std::fs::create_dir_all(&storage);
    let _ = std::fs::create_dir_all(&temp);
    files::mount_at('G', title_dir);
    files::mount_at('T', &temp);
    crate::live::line(&format!(
        "title {:08X} (store {:?}), storage {}, G: {}, T: {}, console {}",
        title.id,
        title.store_id,
        storage.display(),
        title_dir.display(),
        temp.display(),
        console::current().name()
    ));
    runtime::set_title(runtime::Title { storage, ..title });
    // The console model's title memory, for the working set statistics.
    let (gpu_optimal, standard) = console::current().title_memory();
    arclab_system::xmem::set_title_limit(gpu_optimal, standard);
    // The title's own libraries, in its folder: mapped as it imports or loads them.
    crate::title_dll::set_folder(title_dir);
    crate::title_dll::set_tls_dir(
        &options
            .workdir
            .parent()
            .map_or_else(|| options.workdir.join("tls"), |p| p.join("tls")),
    );
    runtime::set_title_dll_loader(Box::new(crate::title_dll::load_attached));
    runtime::set_title_exports(Box::new(crate::title_dll::export_at));
    arclab_services::loader::set_hooks(arclab_services::loader::Hooks {
        locate: place,
        note_title_output: |line| crate::live::line(&format!("title says: {line}")),
    });
}

#[cfg(test)]
mod tests {
    use super::{Peek, peeks_from};

    #[test]
    fn peeks_read_as_written_and_damaged_ones_are_left_out() {
        assert_eq!(
            peeks_from("0x929cf18:8, *0x929cf20:0x38#3,16:4"),
            vec![
                Peek {
                    offset: 0x929cf18,
                    bytes: 8,
                    through_pointer: false,
                    add: 0,
                    count: 1
                },
                Peek {
                    offset: 0x929cf20,
                    bytes: 0x38,
                    through_pointer: true,
                    add: 0,
                    count: 3
                },
                Peek {
                    offset: 16,
                    bytes: 4,
                    through_pointer: false,
                    add: 0,
                    count: 1
                },
            ]
        );
        assert!(peeks_from("").is_empty());
        assert!(peeks_from("0x12,:8,zz:4,*0x10:#,0x10:0xzz").is_empty());
        assert_eq!(peeks_from("0x10:100000")[0].bytes, 256);
        assert_eq!(peeks_from("*0x10:8#1000")[0].count, 64);
        let field = peeks_from("*0x9ae99b8+0x3ced0:32")[0];
        assert_eq!((field.offset, field.add, field.bytes), (0x9ae99b8, 0x3ced0, 32));
        assert!(peeks_from("0x10+8:4").is_empty(), "an addition needs a pointer");
    }
}
