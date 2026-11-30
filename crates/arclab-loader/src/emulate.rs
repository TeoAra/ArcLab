//! Functions ArcLab serves itself at milestone 1.
//!
//! The title must find itself where Windows would answer for ArcLab (its module handle,
//! file name, exports, command line), must not end this process, start threads, load
//! modules, open files for writing or create COM objects yet. What it asks for is written
//! down ([`asked`]) for the run's report.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, ERROR_MOD_NOT_FOUND, ERROR_NOT_SUPPORTED, SetLastError,
};
use windows_sys::Win32::Storage::FileSystem::CreateFileW;
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleFileNameA, GetModuleFileNameW, GetModuleHandleA, GetModuleHandleW, GetProcAddress,
};

/// The functions ArcLab serves itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Emu {
    GetModuleHandleW,
    GetModuleHandleA,
    GetModuleFileNameW,
    GetModuleFileNameA,
    GetProcAddress,
    LoadLibraryW,
    LoadLibraryExW,
    LoadLibraryExA,
    FreeLibrary,
    GetCommandLineA,
    SetUnhandledExceptionFilter,
    TerminateProcess,
    CreateThread,
    CreateFileW,
    CoCreateInstance,
    Exit,
    Abort,
    CExit,
}

impl Emu {
    /// The emulation for an import, if ArcLab serves it (`module` in lower case).
    pub fn for_import(module: &str, function: &str) -> Option<Emu> {
        let core = module.starts_with("api-ms-win-core-");
        let runtime = module == "api-ms-win-crt-runtime-l1-1-0.dll";
        Some(match function {
            "GetModuleHandleW" if core => Emu::GetModuleHandleW,
            "GetModuleHandleA" if core => Emu::GetModuleHandleA,
            "GetModuleFileNameW" if core => Emu::GetModuleFileNameW,
            "GetModuleFileNameA" if core => Emu::GetModuleFileNameA,
            "GetProcAddress" if core => Emu::GetProcAddress,
            "LoadLibraryW" if core => Emu::LoadLibraryW,
            "LoadLibraryExW" if core => Emu::LoadLibraryExW,
            "LoadLibraryExA" if core => Emu::LoadLibraryExA,
            "FreeLibrary" if core => Emu::FreeLibrary,
            "GetCommandLineA" if core => Emu::GetCommandLineA,
            "SetUnhandledExceptionFilter" if core => Emu::SetUnhandledExceptionFilter,
            "TerminateProcess" if core => Emu::TerminateProcess,
            "CreateThread" if core => Emu::CreateThread,
            "CreateFileW" if core => Emu::CreateFileW,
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
        Emu::GetModuleHandleW => get_module_handle_w as *const () as usize,
        Emu::GetModuleHandleA => get_module_handle_a as *const () as usize,
        Emu::GetModuleFileNameW => get_module_file_name_w as *const () as usize,
        Emu::GetModuleFileNameA => get_module_file_name_a as *const () as usize,
        Emu::GetProcAddress => get_proc_address as *const () as usize,
        Emu::LoadLibraryW => load_library_w as *const () as usize,
        Emu::LoadLibraryExW => load_library_ex_w as *const () as usize,
        Emu::LoadLibraryExA => load_library_ex_a as *const () as usize,
        Emu::FreeLibrary => free_library as *const () as usize,
        Emu::GetCommandLineA => get_command_line_a as *const () as usize,
        Emu::SetUnhandledExceptionFilter => set_unhandled_exception_filter as *const () as usize,
        Emu::TerminateProcess => terminate_process as *const () as usize,
        Emu::CreateThread => create_thread as *const () as usize,
        Emu::CreateFileW => create_file_w as *const () as usize,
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
    pub size: usize,
    pub path: PathBuf,
    /// Exports by name and by ordinal, as addresses.
    pub exports: HashMap<String, usize>,
    pub ordinals: HashMap<u32, usize>,
}

struct TitleStrings {
    title: Title,
    wide: Vec<u16>,
    narrow: Vec<u8>,
    file_lower: String,
    command_line: Vec<u8>,
}

static TITLE: OnceLock<TitleStrings> = OnceLock::new();

/// Sets the title the emulations answer for (once).
pub fn set_title(title: Title) {
    let text = title.path.to_string_lossy().into_owned();
    let file_lower = title
        .path
        .file_name()
        .map(|f| f.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let command_line = format!("\"{text}\"\0").into_bytes();
    let _ = TITLE.set(TitleStrings {
        wide: text.encode_utf16().collect(),
        narrow: text.into_bytes(),
        file_lower,
        command_line,
        title,
    });
}

fn title() -> Option<&'static TitleStrings> {
    TITLE.get()
}

/// What the title asked for that ArcLab did not give or wants to show.
#[derive(Debug, Default, Clone)]
pub struct Asked {
    pub libraries: Vec<String>,
    pub procedures: Vec<String>,
    pub files_read: Vec<String>,
    pub files_refused: Vec<String>,
    pub com_classes: Vec<String>,
    pub threads: Vec<usize>,
    pub exception_filter: Option<usize>,
}

static ASKED: Mutex<Asked> = Mutex::new(Asked {
    libraries: Vec::new(),
    procedures: Vec::new(),
    files_read: Vec::new(),
    files_refused: Vec::new(),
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

fn push(list: &mut Vec<String>, item: String) {
    if list.len() < MOST && !list.contains(&item) {
        list.push(item);
    }
}

/// A NUL-terminated UTF-16 string (at most 32,767 units).
unsafe fn wide_str(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0;
    // SAFETY: the caller passes a NUL-terminated string.
    while len < 32_767 && unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` units were just read.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) })
}

/// A NUL-terminated byte string (at most 32,767 bytes).
unsafe fn narrow_str(p: *const u8) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0;
    // SAFETY: the caller passes a NUL-terminated string.
    while len < 32_767 && unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` bytes were just read.
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(p, len) }).into_owned()
}

/// Whether a module name the title asks for names the title itself.
fn names_title(name: &str) -> bool {
    let Some(t) = title() else { return false };
    let file = name
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(name)
        .to_ascii_lowercase();
    file == t.file_lower || format!("{file}.exe") == t.file_lower
}

/// Ends the title's run: records how, then ends the calling thread.
fn end_title(code: u32, how: &'static str) -> ! {
    crate::run::title_ended(crate::run::Outcome::Exited { code, how });
    crate::tls::restore();
    // SAFETY: ends the calling (title) thread.
    unsafe { windows_sys::Win32::System::Threading::ExitThread(code) }
}

unsafe extern "system" fn get_module_handle_w(name: *const u16) -> usize {
    match title() {
        Some(t) if name.is_null() => t.title.base,
        // SAFETY: the title passes a NUL-terminated name.
        Some(t) if names_title(&unsafe { wide_str(name) }) => t.title.base,
        // SAFETY: as above, for Windows.
        _ => unsafe { GetModuleHandleW(name) as usize },
    }
}

unsafe extern "system" fn get_module_handle_a(name: *const u8) -> usize {
    match title() {
        Some(t) if name.is_null() => t.title.base,
        // SAFETY: the title passes a NUL-terminated name.
        Some(t) if names_title(&unsafe { narrow_str(name) }) => t.title.base,
        // SAFETY: as above, for Windows.
        _ => unsafe { GetModuleHandleA(name) as usize },
    }
}

/// Copies `text` into a caller's buffer of `size` units as `GetModuleFileName` does.
unsafe fn copy_name<T: Copy + Default>(text: &[T], buffer: *mut T, size: u32) -> u32 {
    if buffer.is_null() || size == 0 {
        // SAFETY: the thread's last error.
        unsafe { SetLastError(ERROR_INSUFFICIENT_BUFFER) };
        return 0;
    }
    let room = size as usize - 1;
    let n = text.len().min(room);
    // SAFETY: the caller's buffer holds `size` units.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), buffer, n);
        *buffer.add(n) = T::default();
        if text.len() > room {
            SetLastError(ERROR_INSUFFICIENT_BUFFER);
            return size;
        }
    }
    n as u32
}

unsafe extern "system" fn get_module_file_name_w(module: usize, buffer: *mut u16, size: u32) -> u32 {
    match title() {
        // SAFETY: the title's buffer of `size` units.
        Some(t) if module == 0 || module == t.title.base => unsafe { copy_name(&t.wide, buffer, size) },
        // SAFETY: as above, for Windows.
        _ => unsafe { GetModuleFileNameW(module as _, buffer, size) },
    }
}

unsafe extern "system" fn get_module_file_name_a(module: usize, buffer: *mut u8, size: u32) -> u32 {
    match title() {
        // SAFETY: the title's buffer of `size` units.
        Some(t) if module == 0 || module == t.title.base => unsafe { copy_name(&t.narrow, buffer, size) },
        // SAFETY: as above, for Windows.
        _ => unsafe { GetModuleFileNameA(module as _, buffer, size) },
    }
}

unsafe extern "system" fn get_proc_address(module: usize, name: *const u8) -> usize {
    let by_ordinal = (name as usize) < 0x1_0000;
    // SAFETY: a name the title passes NUL-terminated, unless it is an ordinal.
    let label = if by_ordinal {
        format!("#{}", name as usize)
    } else {
        unsafe { narrow_str(name) }
    };
    if let Some(t) = title()
        && module == t.title.base
    {
        return if by_ordinal {
            t.title.ordinals.get(&(name as u32)).copied().unwrap_or(0)
        } else {
            t.title.exports.get(&label).copied().unwrap_or(0)
        };
    }
    note(|a| push(&mut a.procedures, label));
    // SAFETY: as the title passed them, for Windows.
    unsafe { GetProcAddress(module as _, name).map_or(0, |f| f as usize) }
}

fn refuse_library(name: String) -> usize {
    note(|a| push(&mut a.libraries, name));
    // SAFETY: the thread's last error.
    unsafe { SetLastError(ERROR_MOD_NOT_FOUND) };
    0
}

unsafe extern "system" fn load_library_w(name: *const u16) -> usize {
    // SAFETY: a NUL-terminated name.
    refuse_library(unsafe { wide_str(name) })
}

unsafe extern "system" fn load_library_ex_w(name: *const u16, _file: usize, _flags: u32) -> usize {
    // SAFETY: a NUL-terminated name.
    refuse_library(unsafe { wide_str(name) })
}

unsafe extern "system" fn load_library_ex_a(name: *const u8, _file: usize, _flags: u32) -> usize {
    // SAFETY: a NUL-terminated name.
    refuse_library(unsafe { narrow_str(name) })
}

extern "system" fn free_library(_module: usize) -> i32 {
    1
}

extern "system" fn get_command_line_a() -> *const u8 {
    title().map_or(c"".as_ptr().cast(), |t| t.command_line.as_ptr())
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

unsafe extern "system" fn create_thread(
    _attributes: usize,
    _stack: usize,
    start: usize,
    _parameter: usize,
    _flags: u32,
    _id: *mut u32,
) -> usize {
    note(|a| {
        if a.threads.len() < MOST {
            a.threads.push(start);
        }
    });
    // SAFETY: the thread's last error.
    unsafe { SetLastError(ERROR_NOT_SUPPORTED) };
    0
}

/// Access rights and dispositions that write, create or delete.
const WRITE_RIGHTS: u32 = 0x4000_0000 // GENERIC_WRITE
    | 0x1000_0000 // GENERIC_ALL
    | 0x0200_0000 // MAXIMUM_ALLOWED
    | 0x0008_0000 // WRITE_OWNER
    | 0x0004_0000 // WRITE_DAC
    | 0x0001_0000 // DELETE
    | 0x0000_0100 // FILE_WRITE_ATTRIBUTES
    | 0x0000_0010 // FILE_WRITE_EA
    | 0x0000_0004 // FILE_APPEND_DATA
    | 0x0000_0002; // FILE_WRITE_DATA

unsafe extern "system" fn create_file_w(
    name: *const u16,
    access: u32,
    share: u32,
    attributes: *const c_void,
    disposition: u32,
    flags: u32,
    template: usize,
) -> usize {
    // SAFETY: a NUL-terminated name.
    let path = unsafe { wide_str(name) };
    // CREATE_NEW, CREATE_ALWAYS, OPEN_ALWAYS and TRUNCATE_EXISTING may create or change a file.
    let writes = access & WRITE_RIGHTS != 0 || matches!(disposition, 1 | 2 | 4 | 5);
    if writes {
        note(|a| push(&mut a.files_refused, path));
        // SAFETY: the thread's last error.
        unsafe { SetLastError(ERROR_ACCESS_DENIED) };
        return usize::MAX; // INVALID_HANDLE_VALUE
    }
    note(|a| push(&mut a.files_read, path));
    // SAFETY: the title's own arguments, read-only access.
    unsafe {
        CreateFileW(
            name,
            access,
            share,
            attributes.cast(),
            disposition,
            flags,
            template as _,
        ) as usize
    }
}

unsafe extern "system" fn co_create_instance(
    class: *const [u8; 16],
    _outer: usize,
    _context: u32,
    _interface: *const [u8; 16],
    out: *mut usize,
) -> u32 {
    if !class.is_null() {
        // SAFETY: the title passes a GUID.
        let g = unsafe { *class };
        let text = format!(
            "{{{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{}}}",
            u32::from_le_bytes([g[0], g[1], g[2], g[3]]),
            u16::from_le_bytes([g[4], g[5]]),
            u16::from_le_bytes([g[6], g[7]]),
            g[8],
            g[9],
            g[10..].iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
        note(|a| push(&mut a.com_classes, text));
    }
    if !out.is_null() {
        // SAFETY: the title's out pointer.
        unsafe { *out = 0 };
    }
    0x8004_0154 // REGDB_E_CLASSNOTREG
}

extern "system" fn exit(code: i32) -> ! {
    end_title(code as u32, "exit")
}

extern "system" fn abort() -> ! {
    end_title(3, "abort")
}

extern "system" fn cexit() {}
