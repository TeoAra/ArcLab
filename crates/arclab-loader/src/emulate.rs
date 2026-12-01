//! Functions ArcLab's loader serves itself: those that keep the run under its control.
//!
//! Module look-ups, files, the life cycle and the game runtime are the services'
//! (`arclab-services`). The loader keeps what decides how a run goes: the title must not end
//! this process (exit, abort, `TerminateProcess` end the title's thread and the run writes
//! its report), must not replace ArcLab's crash filter, must see its own command line, and
//! its threads must hear of their start and end as the title's TLS callbacks expect. COM
//! objects come from Windows only for the classes a milestone needs (the audio endpoints'
//! enumerator so far), the others are refused. What the title asks for is written down
//! ([`asked`]) for the run's report.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::System::Threading::CreateThread;

/// The functions the loader serves itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Emu {
    GetCommandLineA,
    SetUnhandledExceptionFilter,
    TerminateProcess,
    CreateThread,
    CoCreateInstance,
    Exit,
    Abort,
    CExit,
}

impl Emu {
    /// The emulation for an import, if the loader serves it (`module` in lower case).
    pub fn for_import(module: &str, function: &str) -> Option<Emu> {
        let core = module.starts_with("api-ms-win-core-");
        let runtime = module == "api-ms-win-crt-runtime-l1-1-0.dll";
        Some(match function {
            "GetCommandLineA" if core => Emu::GetCommandLineA,
            "SetUnhandledExceptionFilter" if core => Emu::SetUnhandledExceptionFilter,
            "TerminateProcess" if core => Emu::TerminateProcess,
            "CreateThread" if core => Emu::CreateThread,
            "CoCreateInstance" if core => Emu::CoCreateInstance,
            "exit" | "_exit" if runtime => Emu::Exit,
            "abort" | "terminate" if runtime => Emu::Abort,
            "_cexit" | "_c_exit" if runtime => Emu::CExit,
            _ => return None,
        })
    }
}

/// The address of an emulation (what its thunk jumps to).
pub fn address(e: Emu) -> usize {
    match e {
        Emu::GetCommandLineA => get_command_line_a as *const () as usize,
        Emu::SetUnhandledExceptionFilter => set_unhandled_exception_filter as *const () as usize,
        Emu::TerminateProcess => terminate_process as *const () as usize,
        Emu::CreateThread => create_thread as *const () as usize,
        Emu::CoCreateInstance => co_create_instance as *const () as usize,
        Emu::Exit => exit as *const () as usize,
        Emu::Abort => abort as *const () as usize,
        Emu::CExit => cexit as *const () as usize,
    }
}

/// What the emulations need to know of the title.
#[derive(Debug)]
pub struct Title {
    pub base: usize,
    pub path: PathBuf,
    /// Its TLS callbacks, run when its threads start and end.
    pub tls_callbacks: Vec<usize>,
}

struct TitleState {
    title: Title,
    command_line: Vec<u8>,
}

static TITLE: OnceLock<TitleState> = OnceLock::new();

/// Sets the title the emulations answer for (once).
pub fn set_title(title: Title) {
    let command_line = format!("\"{}\"\0", title.path.to_string_lossy()).into_bytes();
    let _ = TITLE.set(TitleState { title, command_line });
}

/// What the title asked for that ArcLab did not give or wants to show.
#[derive(Debug, Default, Clone)]
pub struct Asked {
    pub com_classes: Vec<String>,
    pub threads: Vec<usize>,
    pub exception_filter: Option<usize>,
}

static ASKED: Mutex<Asked> = Mutex::new(Asked {
    com_classes: Vec::new(),
    threads: Vec::new(),
    exception_filter: None,
});

/// A copy of what was asked for so far (`try_lock`: may be read from an exception handler).
pub fn asked() -> Asked {
    ASKED.try_lock().map(|a| a.clone()).unwrap_or_default()
}

/// Keeps at most this many entries of each list.
const MOST: usize = 200;

fn note(add: impl FnOnce(&mut Asked)) {
    if let Ok(mut a) = ASKED.lock() {
        add(&mut a);
    }
}

/// Ends the title's run: records how, then ends the calling thread.
fn end_title(code: u32, how: &'static str) -> ! {
    crate::run::title_ended(crate::run::Outcome::Exited { code, how });
    // SAFETY: ends the calling (title) thread.
    unsafe { windows_sys::Win32::System::Threading::ExitThread(code) }
}

extern "system" fn get_command_line_a() -> *const u8 {
    TITLE
        .get()
        .map_or(c"".as_ptr().cast(), |t| t.command_line.as_ptr())
}

extern "system" fn set_unhandled_exception_filter(filter: usize) -> usize {
    note(|a| a.exception_filter = Some(filter));
    0
}

extern "system" fn terminate_process(process: usize, code: u32) -> i32 {
    // The pseudo-handle of the current process is -1.
    if process == usize::MAX {
        end_title(code, "TerminateProcess");
    }
    0
}

/// Runs the title's TLS callbacks for a thread (`reason` 2: it starts, 3: it ends).
fn thread_notice(reason: u32) {
    if let Some(t) = TITLE.get() {
        for &callback in &t.title.tls_callbacks {
            // SAFETY: a TLS callback of the mapped title (PIMAGE_TLS_CALLBACK).
            let f: unsafe extern "system" fn(usize, u32, usize) = unsafe { std::mem::transmute(callback) };
            unsafe { f(t.title.base, reason, 0) };
        }
    }
}

/// What a title thread starts with.
struct Start {
    routine: usize,
    parameter: usize,
}

/// Every title thread starts here: Windows gave it its copy of the title's TLS template;
/// the title's TLS callbacks hear of its start and end around the title's routine.
unsafe extern "system" fn title_thread(context: *mut c_void) -> u32 {
    // SAFETY: the box `create_thread` made for this thread.
    let start = unsafe { Box::from_raw(context.cast::<Start>()) };
    thread_notice(2);
    // SAFETY: the title's thread routine (LPTHREAD_START_ROUTINE).
    let routine: unsafe extern "system" fn(usize) -> u32 = unsafe { std::mem::transmute(start.routine) };
    let code = unsafe { routine(start.parameter) };
    thread_notice(3);
    code
}

unsafe extern "system" fn create_thread(
    attributes: *const c_void,
    stack: usize,
    routine: usize,
    parameter: usize,
    flags: u32,
    id: *mut u32,
) -> usize {
    note(|a| {
        if a.threads.len() < MOST {
            a.threads.push(routine);
        }
    });
    let context = Box::into_raw(Box::new(Start { routine, parameter }));
    // SAFETY: the title's own arguments, with ArcLab's start routine in front of its own.
    let thread = unsafe {
        CreateThread(
            attributes.cast(),
            stack,
            Some(title_thread),
            context.cast(),
            flags,
            id,
        )
    };
    if thread.is_null() {
        // SAFETY: the box was not handed to a thread.
        drop(unsafe { Box::from_raw(context) });
    }
    thread as usize
}

/// `MMDeviceEnumerator`, the audio endpoints' enumerator (`{bcde0395-e52f-467c-8e3d-c4579291692e}`).
/// The title's audio engine asks for it when it starts and counts the render endpoints through
/// it; refused, the engine went on with none, its lock stayed held by a job worker, its thread
/// stopped 1.2 s in, and the story's loading, which waits for the engine's frames, never ended
/// (measured). Windows' own enumerator gives the PC's endpoints, through the same interfaces
/// the console has.
const MM_DEVICE_ENUMERATOR: [u8; 16] = [
    0x95, 0x03, 0xde, 0xbc, 0x2f, 0xe5, 0x7c, 0x46, 0x8e, 0x3d, 0xc4, 0x57, 0x92, 0x91, 0x69, 0x2e,
];

/// The COM classes the title gets from Windows; the others are refused.
const WINDOWS_CLASSES: &[[u8; 16]] = &[MM_DEVICE_ENUMERATOR];

/// `CoCreateInstance`: the classes in [`WINDOWS_CLASSES`] from Windows, the others refused
/// (`REGDB_E_CLASSNOTREG`); each class asked for goes to the run's report with its answer.
unsafe extern "system" fn co_create_instance(
    class: *const [u8; 16],
    outer: usize,
    context: u32,
    interface: *const [u8; 16],
    out: *mut usize,
) -> u32 {
    if class.is_null() {
        return 0x8007_0057; // E_INVALIDARG
    }
    // SAFETY: the title passes a GUID.
    let g = unsafe { *class };
    let from_windows = WINDOWS_CLASSES.contains(&g);
    let result = if from_windows {
        // SAFETY: the title's own arguments, as `CoCreateInstance` takes them.
        unsafe {
            windows_sys::Win32::System::Com::CoCreateInstance(
                class.cast(),
                outer as *mut c_void,
                context,
                interface.cast(),
                out.cast(),
            ) as u32
        }
    } else {
        if !out.is_null() {
            // SAFETY: the title's out pointer.
            unsafe { *out = 0 };
        }
        0x8004_0154 // REGDB_E_CLASSNOTREG
    };
    let text = format!(
        "{{{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{}}} {} ({result:#x})",
        u32::from_le_bytes([g[0], g[1], g[2], g[3]]),
        u16::from_le_bytes([g[4], g[5]]),
        u16::from_le_bytes([g[6], g[7]]),
        g[8],
        g[9],
        g[10..].iter().map(|b| format!("{b:02x}")).collect::<String>(),
        if from_windows { "from Windows" } else { "refused" }
    );
    note(|a| {
        if a.com_classes.len() < MOST && !a.com_classes.contains(&text) {
            a.com_classes.push(text);
        }
    });
    result
}

extern "system" fn exit(code: i32) -> ! {
    end_title(code as u32, "exit")
}

extern "system" fn abort() -> ! {
    end_title(3, "abort")
}

extern "system" fn cexit() {}
