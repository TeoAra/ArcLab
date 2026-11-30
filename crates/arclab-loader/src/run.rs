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
    services(path, mapped.base(), options);

    let summary = bind::bind(&image, &mapped)?;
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
    title_ended(Outcome::Crashed {
        code: record.ExceptionCode as u32,
        address,
        detail: describe(record.ExceptionCode, address, &record.ExceptionInformation),
    });
    // SAFETY: ends the thread that faulted; the waiting thread writes the report.
    unsafe { ExitThread(record.ExceptionCode as u32) }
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
    // Title DLLs (in its folder) are mapped by a later milestone: none yet.
    runtime::set_title_dll_loader(Box::new(|_| Ok(None)));
    arclab_services::loader::set_hooks(arclab_services::loader::Hooks {
        locate: place,
        note_title_output: |line| crate::live::line(&format!("title says: {line}")),
    });
}
